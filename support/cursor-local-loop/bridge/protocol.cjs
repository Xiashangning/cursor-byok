// Length-prefixed JSON frames shared by the Rust supervisor and the Node
// bridge. Binary payloads travel only in data_base64.
"use strict";

const PROTOCOL_VERSION = 2;
const MAX_BINARY_BYTES = 64 * 1024 * 1024;
const BASE64_MAX = 4 * Math.ceil(MAX_BINARY_BYTES / 3);
const ENVELOPE_MAX = 64 * 1024;
const MAX_FRAME_BYTES = BASE64_MAX + ENVELOPE_MAX;
const MAX_QUEUE_FRAMES = 64;
const MAX_QUEUE_BYTES = 96 * 1024 * 1024;
const MAX_PENDING_RESPONSES = 256;
const WRITE_ADMISSION_TIMEOUT_MS = 30_000;
const MAX_CORRELATION_ID = 4294967295;
const MAX_EVENT_ID = 9007199254740991n;

const RETRY_ACTIONS = new Set(["never", "new-request", "explicit-model"]);
const RETRY_CONTEXTS = new Set(["run", "switch"]);
const SWITCH_RESULT_STATUSES = new Set(["equal", "error"]);
const TURN_ADMISSION_STATUSES = new Set(["accepted", "rejected"]);
const TURN_CANCEL_ACK_STATUSES = new Set(["accepted", "already_settled", "stale"]);
const TURN_OUTCOMES = new Set(["completed", "cancelled", "error"]);
const TURN_REASONS = new Set([
  "completed",
  "user",
  "client-disconnected",
  "model-switch",
  "shutdown",
  "superseded",
  "lifecycle-ended",
  "timeout",
  "provider-failure",
  "protocol-failure",
  "recovery-timeout",
  "internal-error",
]);
const TURN_CANCELLED_REASONS = new Set([
  "user",
  "client-disconnected",
  "model-switch",
  "shutdown",
  "superseded",
  "lifecycle-ended",
  "timeout",
]);
const TURN_ERROR_REASONS = new Set([
  "provider-failure",
  "protocol-failure",
  "recovery-timeout",
  "internal-error",
]);
const TURN_DRAIN_STATUSES = new Set(["drained", "timeout", "disconnected", "not_applicable"]);
const SHUTDOWN_ACK_STATUSES = new Set(["clean", "forced", "failed"]);
const SHUTDOWN_SETTLEMENTS = new Set(["settled", "unsettled"]);
const CANCEL_CODES = new Set(["user", "model-switch", "shutdown", "lifecycle-ended", "timeout", "client-disconnected"]);
const CANCEL_RESULT_STATUSES = new Set(["cancelled", "already_cancelled"]);
const FINISH_RESULT_STATUSES = new Set(["finished", "aborted", "already_finished"]);

class BridgeProtocolError extends Error {
  constructor(code, message, options = {}) {
    super(message);
    this.name = "BridgeProtocolError";
    this.code = code;
    this.retry = options.retry || "never";
    this.fatal = options.fatal === true;
  }
}

function protocolError(code, message, options) {
  return new BridgeProtocolError(code, message, options);
}

function truncateUtf8(value, maxBytes = 4096) {
  const buffer = Buffer.from(String(value), "utf8");
  if (buffer.length <= maxBytes) return buffer.toString("utf8");
  let end = maxBytes;
  while (end > 0 && (buffer[end] & 0xc0) === 0x80) end -= 1;
  return buffer.subarray(0, end).toString("utf8");
}

function bridgeError(code, message, retry = "never", details = []) {
  return { code, message: truncateUtf8(message), retry, ...(details.length ? { details } : {}) };
}

const CONNECT_CODES = [null, "canceled", "unknown", "invalid_argument", "deadline_exceeded",
  "not_found", "already_exists", "permission_denied", "resource_exhausted", "failed_precondition",
  "aborted", "out_of_range", "unimplemented", "internal", "unavailable", "data_loss", "unauthenticated"];

function connectFailure(error) {
  const rawCode = error?.code;
  const code = typeof rawCode === "number" ? CONNECT_CODES[rawCode] : rawCode;
  const message = typeof error?.message === "string" ? error.message : String(error);
  const retry = error?.retry ?? (["deadline_exceeded", "resource_exhausted", "unavailable"].includes(code)
    ? "new-request" : "never");
  const details = (Array.isArray(error?.details) ? error.details : []).flatMap(detail => {
    if (typeof detail?.type === "string" && typeof detail.value === "string") return [detail];
    if (typeof detail?.type === "string" && detail.value instanceof Uint8Array) {
      return [{ type: detail.type, value: Buffer.from(detail.value).toString("base64") }];
    }
    if (typeof detail?.getType === "function" && typeof detail.toBinary === "function") {
      return [{ type: detail.getType().typeName, value: Buffer.from(detail.toBinary()).toString("base64") }];
    }
    return [];
  });
  return { code: typeof code === "string" ? code : "protocol-error", message, retry, details };
}

function invocationFailure(error) {
  const { code, message } = connectFailure(error);
  const index = CONNECT_CODES.indexOf(code);
  const details = (Array.isArray(error?.details) ? error.details : []).flatMap((detail) => {
    if (typeof detail?.type === "string" && detail.value instanceof Uint8Array) return [detail];
    if (typeof detail?.getType === "function" && typeof detail.toBinary === "function") {
      return [{ type: detail.getType().typeName, value: detail.toBinary() }];
    }
    return [];
  });
  return { code: index > 0 ? index : 13, message: error?.rawMessage ?? message, details };
}

const ID = "id";
const SHA256 = "sha256";
const EVENT_ID = "eventId";
const CORRELATION = "correlationId";
const RESPONSE_TO = "responseTo";
const SWITCH_REVISION = "switchRevision";
const BYTES = "bytes";
const OBJECT = "object";
const STRING = "string";
const NULLABLE_OBJECT = "nullableObject";
const ENUM = "enum";
const USAGE = "usage";

function field(type, options = {}) {
  return { type, ...options };
}

const selectText = field(STRING, { min: 1, max: 64 });
const reason = field(OBJECT, { validate: validateCancelReason });
const runCancelReason = field(OBJECT, { validate: validateRunCancelReason });
const switchReason = field(OBJECT, { validate: validateModelSwitchReason });
const errorObject = field(OBJECT, { validate: validateBridgeError });

const COMMON_REQUIRED = {
  protocol_version: field("literal", { value: PROTOCOL_VERSION }),
  type: field(STRING, { min: 1, max: 64 }),
  lifecycle_id: field(ID),
};

const FRAMES = {
  hello: {
    direction: "R2N",
    required: {
      client_version: field(STRING, { min: 1, max: 64 }),
      target: field(STRING, { min: 1, max: 64 }),
      storage_dir: field(STRING, { min: 1, max: 4096 }),
      data_dir: field(STRING, { min: 1, max: 4096 }),
      model_catalog_version: field(STRING, { min: 1, max: 128 }),
      node_version: field(STRING, { min: 1, max: 64 }),
      runtime_sha256: field(SHA256),
      manifest_sha256: field(SHA256),
    },
  },
  hello_ready: {
    direction: "N2R",
    required: {
      client_version: field(STRING, { min: 1, max: 64 }),
      target: field(STRING, { min: 1, max: 64 }),
      manifest_sha256: field(SHA256),
    },
  },
  run_request: {
    direction: "R2N",
    required: {
      correlation_id: field(CORRELATION),
      request_id: field(ID),
      session_id: field(ID),
      turn_id: field(ID),
      data_base64: field(BYTES),
      model_selection: field(OBJECT, { validate: validateModelSelection }),
      model_config_fingerprint: field(SHA256),
      conversation_identity: field(OBJECT, { validate: validateConversationIdentity }),
      workspace_override: field(NULLABLE_OBJECT, { validate: validateWorkspaceOverride }),
      switch_revision: field(SWITCH_REVISION, { nullable: true }),
      generate_image_enabled: field("bool"),
    },
  },
  turn_admission: {
    direction: "N2R",
    required: {
      response_to: field(RESPONSE_TO),
      request_id: field(ID),
      session_id: field(ID),
      turn_id: field(ID),
      status: field(ENUM, { values: TURN_ADMISSION_STATUSES }),
      error: field(OBJECT, { nullable: true, validate: validateBridgeError }),
    },
  },
  client_message: {
    direction: "R2N",
    required: {
      request_id: field(ID),
      session_id: field(ID),
      turn_id: field(ID),
      data_base64: field(BYTES),
    },
  },
  run_cancel: {
    direction: "R2N",
    required: { correlation_id: field(CORRELATION), request_id: field(ID), turn_id: field(ID), reason: runCancelReason },
  },
  turn_cancel_ack: {
    direction: "N2R",
    required: {
      response_to: field(RESPONSE_TO),
      request_id: field(ID),
      turn_id: field(ID),
      status: field(ENUM, { values: TURN_CANCEL_ACK_STATUSES }),
    },
  },
  server_message: {
    direction: "N2R",
    required: {
      request_id: field(ID),
      session_id: field(ID),
      turn_id: field(ID),
      event_id: field(EVENT_ID),
      data_base64: field(BYTES),
    },
  },
  turn_end: {
    direction: "N2R",
    required: {
      request_id: field(ID),
      session_id: field(ID),
      turn_id: field(ID),
      event_id: field(EVENT_ID),
      outcome: field(ENUM, { values: TURN_OUTCOMES }),
      reason: field(ENUM, { values: TURN_REASONS }),
      drain: field(OBJECT, { validate: validateTurnDrain }),
      usage: field(USAGE, { nullable: true }),
      error: field(OBJECT, { nullable: true, validate: validateBridgeError }),
    },
  },
  checkpoint_barrier: {
    direction: "both",
    required: {
      correlation_id: field(CORRELATION),
      request_id: field(ID, { nullable: true }),
      session_id: field(ID, { nullable: true }),
      turn_id: field(ID, { nullable: true }),
      switch_id: field(ID),
      switch_revision: field(SWITCH_REVISION),
      mode: field(ENUM, { values: new Set(["export_latest", "reconcile_client"]) }),
      expected_cancellation: field(OBJECT, { nullable: true, validate: validateExpectedCancellation }),
    },
    optional: {
      allow_create: field("bool"),
      retry_context: field(ENUM, { values: RETRY_CONTEXTS }),
      data_base64: field(BYTES),
      model_selection: field(OBJECT, { validate: validateModelSelection }),
      model_config_fingerprint: field(SHA256),
      conversation_identity: field(OBJECT, { validate: validateConversationIdentity }),
      workspace_override: field(NULLABLE_OBJECT, { validate: validateWorkspaceOverride }),
    },
  },
  checkpoint_result: {
    direction: "both",
    required: {
      response_to: field(RESPONSE_TO),
      request_id: field(ID, { nullable: true }),
      switch_id: field(ID),
      switch_revision: field(SWITCH_REVISION),
      mode: field(ENUM, { values: new Set(["export_latest", "reconcile_client"]) }),
      session_id: field(ID, { nullable: true }),
      last_event_id: field(EVENT_ID, { nullable: true }),
      error: field(OBJECT, { nullable: true, validate: validateBridgeError }),
    },
    optional: {
      data_base64: field(BYTES),
    },
  },
  checkpoint_blob: {
    direction: "both",
    required: {
      hash: field(SHA256),
      data_base64: field(BYTES),
    },
    optional: {
      correlation_id: field(CORRELATION),
      response_to: field(RESPONSE_TO),
    },
  },
  finish_model_switch: {
    direction: "R2N",
    required: {
      correlation_id: field(CORRELATION),
      switch_id: field(ID),
      switch_revision: field(SWITCH_REVISION),
      request_id: field(ID),
      turn_id: field(ID),
      reason: switchReason,
    },
  },
  switch_model_result: {
    direction: "N2R",
    required: {
      response_to: field(RESPONSE_TO),
      switch_id: field(ID),
      session_id: field(ID, { nullable: true }),
      status: field(ENUM, { values: SWITCH_RESULT_STATUSES }),
      last_event_id: field(EVENT_ID, { nullable: true }),
      delivery: field(OBJECT, { nullable: true, validate: validateSwitchDelivery }),
      error: field(OBJECT, { nullable: true, validate: validateBridgeError }),
    },
    optional: {
      data_base64: field(BYTES),
    },
  },
  exec_event: {
    direction: "N2R",
    required: {
      request_id: field(ID),
      session_id: field(ID),
      turn_id: field(ID),
      event_id: field(EVENT_ID),
      direction: field(ENUM, { values: new Set(["to_client", "from_client"]) }),
      data_base64: field(BYTES),
    },
  },
  inference_run_request: {
    direction: "N2R",
    required: {
      correlation_id: field(CORRELATION),
      inference_run_id: field(ID),
      session_id: field(ID),
      request_id: field(ID),
      data_base64: field(BYTES),
      model_selection: field(OBJECT, { validate: validateModelSelection }),
      model_config_fingerprint: field(SHA256),
    },
  },
  inference_run_ready: {
    direction: "R2N",
    required: {
      response_to: field(RESPONSE_TO),
      inference_run_id: field(ID),
      data_base64: field(BYTES),
    },
    optional: {
      subagent_catalog_description: field(STRING, { min: 0, max: 1_048_576 }),
    },
  },
  inference_invoke: {
    direction: "N2R",
    required: {
      correlation_id: field(CORRELATION),
      inference_run_id: field(ID),
      wire_invocation_id: field(ID),
      data_base64: field(BYTES),
    },
  },
  inference_stream: {
    direction: "R2N",
    required: {
      response_to: field(RESPONSE_TO),
      inference_run_id: field(ID),
      wire_invocation_id: field(ID),
      data_base64: field(BYTES),
    },
    optional: { end: field("bool") },
  },
  inference_cancel: {
    direction: "N2R",
    required: {
      correlation_id: field(CORRELATION),
      inference_run_id: field(ID),
      wire_invocation_id: field(ID),
    },
  },
  inference_cancel_result: {
    direction: "R2N",
    required: {
      response_to: field(RESPONSE_TO),
      inference_run_id: field(ID),
      wire_invocation_id: field(ID),
      status: field(ENUM, { values: CANCEL_RESULT_STATUSES }),
    },
  },
  inference_finish: {
    direction: "N2R",
    required: {
      correlation_id: field(CORRELATION), inference_run_id: field(ID), data_base64: field(BYTES),
    },
  },
  inference_finish_result: {
    direction: "R2N",
    required: {
      response_to: field(RESPONSE_TO),
      inference_run_id: field(ID),
      status: field(ENUM, { values: FINISH_RESULT_STATUSES }),
      cancelled_invocation_ids: field("stringList", { max: 256 }),
    },
  },
  inference_client_heartbeat: {
    direction: "N2R",
    required: { inference_run_id: field(ID) },
  },
  inference_heartbeat: {
    direction: "R2N",
    required: { inference_run_id: field(ID) },
  },
  agent_tool_request: {
    direction: "N2R",
    required: {
      correlation_id: field(CORRELATION),
      tool: selectText,
      data_base64: field(BYTES),
    },
  },
  agent_tool_cancel: {
    direction: "N2R",
    required: { request_correlation_id: field(CORRELATION) },
  },
  agent_tool_result: {
    direction: "R2N",
    required: {
      response_to: field(RESPONSE_TO),
      tool: selectText,
      data_base64: field(BYTES, { nullable: true }),
      error: field(OBJECT, { nullable: true, validate: validateBridgeError }),
    },
  },
  shutdown: {
    direction: "R2N",
    required: { correlation_id: field(CORRELATION), reason: reason },
  },
  shutdown_ack: {
    direction: "N2R",
    required: {
      response_to: field(RESPONSE_TO),
      status: field(ENUM, { values: SHUTDOWN_ACK_STATUSES }),
      turns: field("shutdownTurns"),
      error: field(OBJECT, { nullable: true, validate: validateBridgeError }),
    },
  },
  error: {
    direction: "both",
    optional: {
      request_id: field(ID),
      turn_id: field(ID),
      correlation_id: field(CORRELATION),
      switch_id: field(ID),
      switch_revision: field(SWITCH_REVISION),
    },
    required: {
      code: field(STRING, { min: 1, max: 64 }),
      message: field(STRING, { min: 0, max: 4096 }),
      retry: field(ENUM, { values: RETRY_ACTIONS }),
    },
  },
};

function validateCancelReason(value) {
  assertExactObject(value, ["code", "message"], []);
  if (!CANCEL_CODES.has(value.code)) throw protocolError("frame-decode-error", "invalid cancel reason code");
  assertStringValue(value.message, "reason.message", { min: 0, max: 4096 });
}

function validateRunCancelReason(value) {
  validateCancelReason(value);
  if (value.code === "model-switch") {
    throw protocolError("frame-decode-error", "run_cancel reason must not be model-switch");
  }
}

function validateModelSwitchReason(value) {
  validateCancelReason(value);
  if (value.code !== "model-switch") {
    throw protocolError("frame-decode-error", "finish_model_switch reason must be model-switch");
  }
}

function validateBridgeError(value) {
  assertExactObject(value, ["code", "message", "retry"], ["details"]);
  assertStringValue(value.code, "error.code", { min: 1, max: 64 });
  assertStringValue(value.message, "error.message", { min: 0, max: 4096 });
  if (!RETRY_ACTIONS.has(value.retry)) throw protocolError("frame-decode-error", "invalid error retry action");
  if (value.details !== undefined) {
    if (!Array.isArray(value.details)) throw protocolError("frame-decode-error", "invalid error details");
    for (const detail of value.details) {
      assertExactObject(detail, ["type", "value"], []);
      assertStringValue(detail.type, "error.details.type", { min: 1, max: 1024 });
      assertStringValue(detail.value, "error.details.value", { min: 0, max: 49152 });
      if (Buffer.from(detail.value, "base64").toString("base64") !== detail.value) {
        throw protocolError("frame-decode-error", "invalid error detail base64");
      }
    }
  }
}

function validateTurnDrain(value) {
  assertExactObject(value, ["status", "pending_exec_ids"], []);
  if (!TURN_DRAIN_STATUSES.has(value.status)) {
    throw protocolError("frame-decode-error", "invalid turn drain status");
  }
  if (!Array.isArray(value.pending_exec_ids) || value.pending_exec_ids.length > 256) {
    throw protocolError("frame-decode-error", "invalid turn drain pending_exec_ids");
  }
  const seen = new Set();
  for (const id of value.pending_exec_ids) {
    if (!Number.isSafeInteger(id) || id < 0) {
      throw protocolError("frame-decode-error", "turn drain pending_exec_ids must be non-negative safe integers");
    }
    if (seen.has(id)) throw protocolError("frame-decode-error", "duplicate turn drain pending_exec_id");
    seen.add(id);
  }
  if ((value.status === "drained" || value.status === "not_applicable") && seen.size !== 0) {
    throw protocolError("frame-decode-error", "drained turn drain must not carry pending_exec_ids");
  }
  if ((value.status === "timeout" || value.status === "disconnected") && seen.size === 0) {
    throw protocolError("frame-decode-error", "non-drained turn drain requires pending_exec_ids");
  }
}

function validateShutdownTurns(value) {
  if (!Array.isArray(value) || value.length > 256) {
    throw protocolError("frame-decode-error", "shutdown_ack turns must be a bounded array");
  }
  const seen = new Set();
  for (const turn of value) {
    assertExactObject(turn, ["request_id", "turn_id", "settlement", "drain_status"], []);
    assertIdentifier(turn.request_id, "shutdown turn request_id");
    assertIdentifier(turn.turn_id, "shutdown turn turn_id");
    if (!SHUTDOWN_SETTLEMENTS.has(turn.settlement)) {
      throw protocolError("frame-decode-error", "invalid shutdown turn settlement");
    }
    if (!TURN_DRAIN_STATUSES.has(turn.drain_status)) {
      throw protocolError("frame-decode-error", "invalid shutdown turn drain_status");
    }
    const key = `${turn.request_id}\u0000${turn.turn_id}`;
    if (seen.has(key)) throw protocolError("frame-decode-error", "duplicate shutdown turn identity");
    seen.add(key);
  }
}

function validateModelSelection(value) {
  assertPlainObject(value, "model_selection");
  if (value.kind !== "local" && value.kind !== "official") {
    throw protocolError("frame-decode-error", "model_selection.kind must be local or official");
  }
  if (value.kind === "local") {
    assertStringValue(value.id, "model_selection.id", { min: 1, max: 512 });
  } else {
    assertStringValue(value.model, "model_selection.model", { min: 1, max: 512 });
  }
  if (value.parameters !== undefined) assertPlainObject(value.parameters, "model_selection.parameters");
}

function validateConversationIdentity(value) {
  assertExactObject(
    value,
    ["subagent_kind", "parent_conversation_id", "parent_tool_call_id"],
    ["root_conversation_id"],
  );
  const keys = ["subagent_kind", "parent_conversation_id", "parent_tool_call_id"];
  for (const key of keys) {
    if (value[key] !== null) {
      assertStringValue(value[key], `conversation_identity.${key}`, { min: 1, max: 512 });
    }
  }
  const root = value.root_conversation_id;
  if (root !== undefined && root !== null) {
    assertStringValue(root, "conversation_identity.root_conversation_id", { min: 1, max: 512 });
  }
  const filled = keys.filter((key) => value[key] !== null).length;
  if (filled !== 0 && filled !== keys.length) {
    throw protocolError("frame-decode-error", "conversation_identity must be all null or all present");
  }
  if (filled === 0 && root !== undefined && root !== null) {
    throw protocolError(
      "frame-decode-error",
      "conversation_identity.root_conversation_id requires a child identity",
    );
  }
}

function validateWorkspaceOverride(value) {
  assertExactObject(value, ["repo_root", "worktree_path", "branch", "base_commit", "remote"], []);
  for (const key of ["repo_root", "worktree_path", "branch", "base_commit"]) {
    assertStringValue(value[key], `workspace_override.${key}`, { min: 1, max: 4096 });
  }
  if (typeof value.remote !== "boolean") {
    throw protocolError("frame-decode-error", "workspace_override.remote must be boolean");
  }
}

function validateExpectedCancellation(value) {
  assertExactObject(value, ["switch_id", "request_id", "turn_id", "reason"], []);
  assertStringValue(value.switch_id, "expected_cancellation.switch_id", { min: 1, max: 512 });
  assertStringValue(value.request_id, "expected_cancellation.request_id", { min: 1, max: 512 });
  assertStringValue(value.turn_id, "expected_cancellation.turn_id", { min: 1, max: 512 });
  if (value.reason !== "model-switch") {
    throw protocolError("frame-decode-error", "expected_cancellation.reason must be model-switch");
  }
}

function validateSwitchDelivery(value) {
  assertExactObject(value, ["request_id", "turn_id", "event_id", "checkpoint_update_base64"], []);
  assertStringValue(value.request_id, "delivery.request_id", { min: 1, max: 512 });
  assertStringValue(value.turn_id, "delivery.turn_id", { min: 1, max: 512 });
  assertEventId(value.event_id, "delivery.event_id");
  decodeBase64(value.checkpoint_update_base64);
}

function assertPlainObject(value, label) {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw protocolError("frame-decode-error", `${label} must be an object`);
  }
}

function assertExactObject(value, required, optional) {
  assertPlainObject(value, "object");
  for (const key of required) {
    if (!(key in value)) throw protocolError("frame-decode-error", `missing object field: ${key}`);
  }
  const allowed = new Set([...required, ...optional]);
  for (const key of Object.keys(value)) {
    if (!allowed.has(key)) throw protocolError("frame-decode-error", `unknown object field: ${key}`);
  }
}

function assertStringValue(value, label, { min = 0, max = Infinity } = {}) {
  if (typeof value !== "string") throw protocolError("frame-decode-error", `${label} must be a string`);
  const bytes = Buffer.byteLength(value, "utf8");
  if (bytes < min || bytes > max) {
    throw protocolError("frame-decode-error", `${label} byte length out of range`);
  }
  if (value.includes("\u0000")) throw protocolError("frame-decode-error", `${label} contains NUL`);
}

function assertIdentifier(value, label) {
  assertStringValue(value, label, { min: 1, max: 512 });
}

function assertHex(value, label) {
  if (typeof value !== "string" || !/^[0-9a-f]{64}$/.test(value)) {
    throw protocolError("frame-decode-error", `${label} must be 64 lowercase hex characters`);
  }
}

function assertInteger(value, label, min, max) {
  if (!Number.isInteger(value) || value < min || value > max) {
    throw protocolError("frame-decode-error", `${label} must be an integer in range`);
  }
}

function assertEventId(value, label) {
  if (typeof value !== "string" || !/^[1-9][0-9]*$/.test(value)) {
    throw protocolError("frame-decode-error", `${label} must be a decimal string`);
  }
  if (BigInt(value) > MAX_EVENT_ID) {
    throw protocolError("frame-decode-error", `${label} exceeds the safe integer range`);
  }
}

function decodeBase64(value) {
  if (typeof value !== "string") throw protocolError("frame-decode-error", "data_base64 must be a string");
  if (value.length > BASE64_MAX) throw protocolError("frame-too-large", "base64 payload exceeds 64 MiB");
  if (value.length % 4 !== 0) throw protocolError("frame-decode-error", "base64 length is not a multiple of 4");
  if (!/^[A-Za-z0-9+/]*={0,2}$/.test(value)) {
    throw protocolError("frame-decode-error", "base64 payload is not canonical");
  }
  const bytes = Buffer.from(value, "base64");
  if (bytes.length > MAX_BINARY_BYTES) throw protocolError("frame-too-large", "binary payload exceeds 64 MiB");
  if (bytes.toString("base64") !== value) {
    throw protocolError("frame-decode-error", "base64 payload is not canonical");
  }
  return bytes;
}

function validateField(value, spec, label) {
  if (value === null) {
    if (spec.nullable || spec.type === "nullableObject") return;
    throw protocolError("frame-decode-error", `${label} must not be null`);
  }
  switch (spec.type) {
    case "literal":
      if (value !== spec.value) throw protocolError("frame-decode-error", `${label} has an unsupported value`);
      return;
    case "id":
      assertIdentifier(value, label);
      return;
    case "sha256":
      assertHex(value, label);
      return;
    case "eventId":
      assertEventId(value, label);
      return;
    case "correlationId":
    case "responseTo":
    case "switchRevision":
      assertInteger(value, label, 1, MAX_CORRELATION_ID);
      return;
    case "bytes":
      decodeBase64(value);
      return;
    case "object":
    case "nullableObject":
      assertPlainObject(value, label);
      if (spec.validate) spec.validate(value);
      return;
    case "string":
      assertStringValue(value, label, { min: spec.min ?? 0, max: spec.max ?? Infinity });
      return;
    case "bool":
      if (typeof value !== "boolean") throw protocolError("frame-decode-error", `${label} must be boolean`);
      return;
    case "enum":
      if (!spec.values.has(value)) throw protocolError("frame-decode-error", `${label} has an unsupported value`);
      return;
    case "usage":
      assertPlainObject(value, label);
      for (const [key, entry] of Object.entries(value)) {
        if (!Number.isInteger(entry) || entry < 0 || entry > Number.MAX_SAFE_INTEGER) {
          throw protocolError("frame-decode-error", `${label}.${key} must be a non-negative integer`);
        }
      }
      return;
    case "stringList":
      if (!Array.isArray(value) || value.length > (spec.max ?? Infinity)) {
        throw protocolError("frame-decode-error", `${label} must be a bounded array`);
      }
      for (const entry of value) assertStringValue(entry, `${label}[]`, { min: 1, max: 512 });
      return;
    case "shutdownTurns":
      validateShutdownTurns(value);
      return;
    default:
      throw protocolError("protocol-error", `unhandled frame field type: ${spec.type}`);
  }
}

function validateFrame(frame, options = {}) {
  assertPlainObject(frame, "frame");
  const type = frame.type;
  if (typeof type !== "string" || !Object.hasOwn(FRAMES, type)) {
    throw protocolError("unknown-frame", `unknown frame type: ${String(type)}`);
  }
  const schema = FRAMES[type];
  if (options.direction && schema.direction !== "both" && schema.direction !== options.direction) {
    throw protocolError("unknown-frame", `frame ${type} is not valid in direction ${options.direction}`);
  }
  assertExactObject(
    frame,
    [...Object.keys(COMMON_REQUIRED), ...Object.keys(schema.required || {})],
    Object.keys(schema.optional || {}),
  );
  for (const [name, spec] of Object.entries(COMMON_REQUIRED)) validateField(frame[name], spec, name);
  for (const [name, spec] of Object.entries(schema.required || {})) {
    validateField(frame[name], spec, name);
  }
  for (const [name, spec] of Object.entries(schema.optional || {})) {
    if (frame[name] !== undefined) validateField(frame[name], spec, name);
  }
  if (type === "run_request" || type === "inference_run_request") {
    if (frame.model_selection.kind !== "local") {
      throw protocolError("protocol-error", "local-loop frames require a local model selection");
    }
  }
  if (type === "agent_tool_result") {
    if ((frame.error === null) === (frame.data_base64 === null)) {
      throw protocolError("frame-decode-error", "agent_tool_result requires exactly one of data or error");
    }
  }
  if (type === "checkpoint_blob") {
    if ((frame.correlation_id === undefined) === (frame.response_to === undefined)) {
      throw protocolError("frame-decode-error", "checkpoint_blob requires exactly one correlation id");
    }
  }
  if (type === "checkpoint_barrier") {
    if (frame.mode === "export_latest") {
      if (frame.session_id === null) {
        throw protocolError("frame-decode-error", "export_latest barrier requires a session id");
      }
      if (frame.request_id === null || frame.turn_id === null) {
        throw protocolError("frame-decode-error", "export_latest barrier requires request and turn ids");
      }
      if (frame.expected_cancellation !== null) {
        throw protocolError("frame-decode-error", "export_latest barrier must not carry expected_cancellation");
      }
    } else {
      if (frame.session_id === null || frame.request_id === null) {
        throw protocolError("frame-decode-error", "reconcile_client barrier requires request and session ids");
      }
      if (frame.expected_cancellation === null) {
        throw protocolError("frame-decode-error", "reconcile_client barrier requires expected_cancellation");
      }
      for (const name of [
        "data_base64",
        "model_selection",
        "model_config_fingerprint",
        "conversation_identity",
        "workspace_override",
        "allow_create",
      ]) {
        if (!(name in frame)) throw protocolError("frame-decode-error", `missing frame field: ${name}`);
      }
      if (frame.model_selection.kind !== "local") {
        throw protocolError("protocol-error", "reconcile_client requires a local model selection");
      }
    }
  }
  if (type === "switch_model_result") {
    if ((frame.status === "error") !== (frame.error !== null)) {
      throw protocolError("frame-decode-error", `${type} error must match its status`);
    }
  }
  if (type === "checkpoint_result" && (frame.error !== null) !== (frame.session_id === null)) {
    throw protocolError("frame-decode-error", "checkpoint_result error and session id must agree");
  }
  if (type === "inference_finish_result") {
    const ids = frame.cancelled_invocation_ids;
    const sorted = [...new Set(ids)].sort();
    if (ids.length !== sorted.length || ids.some((id, index) => id !== sorted[index])) {
      throw protocolError("frame-decode-error", "cancelled_invocation_ids must be sorted and unique");
    }
  }
  if (type === "turn_admission") {
    if ((frame.status === "accepted") !== (frame.error === null)) {
      throw protocolError("frame-decode-error", "turn_admission error must match its status");
    }
  }
  if (type === "turn_end") {
    const errorNull = frame.error === null;
    const valid =
      (frame.outcome === "completed" && frame.reason === "completed" && errorNull) ||
      (frame.outcome === "cancelled" && TURN_CANCELLED_REASONS.has(frame.reason) && !errorNull) ||
      (frame.outcome === "error" && TURN_ERROR_REASONS.has(frame.reason) && !errorNull);
    if (!valid) {
      throw protocolError("frame-decode-error", "turn_end outcome, reason, and error do not agree");
    }
  }
  if (type === "shutdown_ack") {
    const errorNull = frame.error === null;
    const allSettled = frame.turns.every((turn) => turn.settlement === "settled");
    const allDrained = frame.turns.every(
      (turn) => turn.drain_status === "drained" || turn.drain_status === "not_applicable",
    );
    const valid =
      (frame.status === "clean" && errorNull && allSettled && allDrained) ||
      (frame.status === "forced" && !errorNull && allSettled) ||
      (frame.status === "failed" && !errorNull);
    if (!valid) {
      throw protocolError("frame-decode-error", "shutdown_ack status, turns, and error do not agree");
    }
  }
  return frame;
}

function encodeFrame(frame, options = {}) {
  validateFrame(frame, options);
  const json = JSON.stringify(frame);
  const bytes = Buffer.from(json, "utf8");
  const base64Length = typeof frame.data_base64 === "string" ? frame.data_base64.length : 0;
  if (bytes.length > MAX_FRAME_BYTES) throw protocolError("frame-too-large", "frame exceeds the protocol limit");
  if (bytes.length - base64Length > ENVELOPE_MAX) {
    throw protocolError("frame-too-large", "frame envelope exceeds 64 KiB");
  }
  const header = Buffer.allocUnsafe(4);
  header.writeUInt32BE(bytes.length, 0);
  return Buffer.concat([header, bytes]);
}

function decodeFrame(buffer, options = {}) {
  if (!Buffer.isBuffer(buffer)) throw new TypeError("decodeFrame requires a Buffer");
  if (buffer.length === 0) throw protocolError("frame-decode-error", "frame is empty");
  if (buffer.length > MAX_FRAME_BYTES) throw protocolError("frame-too-large", "frame exceeds the protocol limit");
  let json;
  try {
    json = new TextDecoder("utf-8", { fatal: true }).decode(buffer);
  } catch {
    throw protocolError("frame-decode-error", "frame is not valid UTF-8");
  }
  let frame;
  try {
    frame = JSON.parse(json);
  } catch {
    throw protocolError("frame-decode-error", "frame is not valid JSON");
  }
  const base64Length = typeof frame?.data_base64 === "string" ? frame.data_base64.length : 0;
  if (buffer.length - base64Length > ENVELOPE_MAX) {
    throw protocolError("frame-too-large", "frame envelope exceeds 64 KiB");
  }
  validateFrame(frame, options);
  Object.defineProperty(frame, "frameBytes", { value: buffer.length, enumerable: false });
  return frame;
}

class FrameReader {
  constructor(options = {}) {
    this.chunks = [];
    this.length = 0;
    this.failed = null;
    this.maxFrameBytes = options.maxFrameBytes || MAX_FRAME_BYTES;
    this.direction = options.direction;
  }

  #compact() {
    if (this.chunks.length > 1) {
      this.chunks = [Buffer.concat(this.chunks, this.length)];
    }
  }

  push(chunk) {
    if (this.failed) throw this.failed;
    if (!Buffer.isBuffer(chunk)) throw new TypeError("FrameReader.push requires a Buffer");
    if (chunk.length === 0) return;
    this.chunks.push(chunk);
    this.length += chunk.length;
  }

  next() {
    if (this.failed) throw this.failed;
    if (this.length < 4) return null;
    this.#compact();
    const buffer = this.chunks[0];
    const declared = buffer.readUInt32BE(0);
    if (declared < 1) {
      this.failed = protocolError("frame-decode-error", "declared frame length is zero", { fatal: true });
      throw this.failed;
    }
    if (declared > this.maxFrameBytes) {
      this.failed = protocolError("frame-too-large", "declared frame length exceeds the protocol limit", {
        fatal: true,
      });
      throw this.failed;
    }
    if (buffer.length < 4 + declared) return null;
    const payload = buffer.subarray(4, 4 + declared);
    const rest = buffer.subarray(4 + declared);
    this.chunks = rest.length > 0 ? [rest] : [];
    this.length = rest.length;
    return decodeFrame(payload, { direction: this.direction });
  }

  end() {
    if (this.failed) throw this.failed;
    if (this.length !== 0) {
      this.failed = protocolError("ipc-eof", "stdin ended inside a frame", { fatal: true });
      throw this.failed;
    }
  }
}

class CorrelationMap {
  constructor(options = {}) {
    this.maxPending = options.maxPending || MAX_PENDING_RESPONSES;
    this.highWater = 0;
    this.pending = new Map();
  }

  allocate() {
    if (this.highWater >= MAX_CORRELATION_ID) {
      throw protocolError("protocol-error", "correlation id space exhausted", { fatal: true });
    }
    this.highWater += 1;
    return this.highWater;
  }

  register(id, registration) {
    if (this.pending.size >= this.maxPending) {
      throw protocolError("response-map-full", "too many pending responses");
    }
    if (this.pending.has(id)) throw protocolError("protocol-error", "correlation id reused");
    this.pending.set(id, registration);
  }

  deliver(responseTo, frame) {
    if (responseTo > this.highWater) {
      throw protocolError("unknown-response-id", "response_to is above the allocated high-water mark", {
        fatal: true,
      });
    }
    const entry = this.pending.get(responseTo);
    if (!entry) return { status: "stale" };
    if (frame.type !== entry.expectedType) {
      throw protocolError(
        "unknown-response-id",
        `response ${frame.type} does not match ${entry.expectedType}`,
        { fatal: true },
      );
    }
    if (entry.mode === "once") {
      this.pending.delete(responseTo);
      entry.resolve(frame);
      return { status: "once" };
    }
    entry.onFrame(frame);
    if (frame.end === true) {
      this.pending.delete(responseTo);
      entry.onEnd();
      return { status: "stream-end" };
    }
    return { status: "stream" };
  }

  rejectAll(error) {
    for (const entry of this.pending.values()) {
      if (entry.mode === "stream") entry.onError(error);
      else entry.reject(error);
    }
    this.pending.clear();
  }

  cancel(id, error) {
    const entry = this.pending.get(id);
    if (!entry) return false;
    this.pending.delete(id);
    if (entry.mode === "stream") entry.onError(error);
    else entry.reject(error);
    return true;
  }
}

class FrameWriter {
  constructor(options) {
    if (!options || !options.stream || typeof options.stream.write !== "function") {
      throw new TypeError("FrameWriter requires a writable stream");
    }
    this.stream = options.stream;
    this.maxFrames = options.maxFrames || MAX_QUEUE_FRAMES;
    this.maxBytes = options.maxBytes || MAX_QUEUE_BYTES;
    this.timeoutMs = options.timeoutMs || WRITE_ADMISSION_TIMEOUT_MS;
    this.direction = options.direction;
    this.pendingFrames = 0;
    this.pendingBytes = 0;
    this.waiters = [];
    this.inFlight = new Set();
    this.closed = false;
  }

  async write(frame) {
    if (this.closed) throw protocolError("shutdown-in-progress", "bridge writer is closed");
    const buffer = encodeFrame(frame, { direction: this.direction });
    await this.#admit(buffer);
  }

  #admit(buffer) {
    return new Promise((resolve, reject) => {
      const waiter = { buffer, resolve, reject, timer: null };
      const admitted = this.#tryAdmit(waiter);
      if (admitted) return;
      waiter.timer = setTimeout(() => {
        const index = this.waiters.indexOf(waiter);
        if (index >= 0) this.waiters.splice(index, 1);
        reject(protocolError("ipc-backpressure-timeout", `write admission waited longer than ${this.timeoutMs}ms`, {
          fatal: true,
        }));
      }, this.timeoutMs);
      this.waiters.push(waiter);
    });
  }

  #tryAdmit(waiter) {
    if (this.pendingFrames >= this.maxFrames || this.pendingBytes + waiter.buffer.length > this.maxBytes) {
      return false;
    }
    this.pendingFrames += 1;
    this.pendingBytes += waiter.buffer.length;
    this.#pump(waiter);
    return true;
  }

  async #pump(waiter) {
    clearTimeout(waiter.timer);
    this.inFlight.add(waiter);
    try {
      await new Promise((resolve, reject) => {
        this.stream.write(waiter.buffer, (error) => (error ? reject(error) : resolve()));
      });
      waiter.resolve();
    } catch (error) {
      waiter.reject(error);
    } finally {
      this.inFlight.delete(waiter);
      this.pendingFrames -= 1;
      this.pendingBytes -= waiter.buffer.length;
      this.#drainWaiters();
    }
  }

  #drainWaiters() {
    for (const waiter of [...this.waiters]) {
      if (this.pendingFrames >= this.maxFrames || this.pendingBytes + waiter.buffer.length > this.maxBytes) continue;
      this.waiters.splice(this.waiters.indexOf(waiter), 1);
      this.#tryAdmit(waiter);
    }
  }

  close() {
    this.closed = true;
    for (const waiter of this.inFlight) {
      waiter.reject(protocolError("shutdown-in-progress", "bridge writer closed while a frame was in flight"));
    }
    for (const waiter of this.waiters) {
      clearTimeout(waiter.timer);
      waiter.reject(protocolError("shutdown-in-progress", "bridge writer closed while waiting for capacity"));
    }
    this.waiters.length = 0;
  }
}

class BoundedQueue {
  constructor(options = {}) {
    this.maxItems = options.maxItems || MAX_QUEUE_FRAMES;
    this.maxBytes = options.maxBytes || MAX_QUEUE_BYTES;
    this.timeoutMs = options.timeoutMs || WRITE_ADMISSION_TIMEOUT_MS;
    this.items = [];
    this.bytes = 0;
    this.accepting = true;
    this.failure = null;
    this.waiters = [];
    this.shifters = [];
    this.dataWaiters = [];
  }

  get length() {
    return this.items.length;
  }

  push(value, size = 1) {
    if (this.failure) return Promise.reject(this.failure);
    if (!this.accepting) {
      return Promise.reject(protocolError("shutdown-in-progress", "queue is not accepting frames"));
    }
    return new Promise((resolve, reject) => {
      const waiter = { value, size, resolve, reject, timer: null };
      if (this.waiters.length === 0 && this.#fits(waiter)) {
        this.#admit(waiter);
        return;
      }
      waiter.timer = setTimeout(() => {
        const index = this.waiters.indexOf(waiter);
        if (index >= 0) this.waiters.splice(index, 1);
        reject(protocolError("ipc-backpressure-timeout", `queue admission waited longer than ${this.timeoutMs}ms`, {
          fatal: true,
        }));
        if (index >= 0) this.#drainWaiters();
      }, this.timeoutMs);
      this.waiters.push(waiter);
    });
  }

  waitForData() {
    if (this.items.length > 0 || !this.accepting || this.failure) return Promise.resolve();
    return new Promise((resolve) => this.dataWaiters.push(resolve));
  }

  #wakeDataWaiters() {
    for (const resolve of this.dataWaiters.splice(0)) resolve();
  }

  shift() {
    if (this.items.length > 0) {
      const item = this.items.shift();
      this.bytes -= item.size;
      this.#drainWaiters();
      return Promise.resolve(item.value);
    }
    if (this.failure) return Promise.reject(this.failure);
    if (!this.accepting) return Promise.resolve(null);
    return new Promise((resolve, reject) => this.shifters.push({ resolve, reject }));
  }

  finish() {
    this.accepting = false;
    for (const waiter of this.waiters) {
      clearTimeout(waiter.timer);
      waiter.reject(protocolError("shutdown-in-progress", "queue closed while waiting for capacity"));
    }
    this.waiters.length = 0;
    if (this.items.length === 0) {
      for (const shifter of this.shifters.splice(0)) shifter.resolve(null);
    } else {
      this.#deliverToShifter();
    }
    this.#wakeDataWaiters();
  }

  fail(error) {
    this.accepting = false;
    this.failure = error;
    for (const waiter of this.waiters) {
      clearTimeout(waiter.timer);
      waiter.reject(error);
    }
    for (const shifter of this.shifters.splice(0)) shifter.reject(error);
    this.waiters.length = 0;
    this.items.length = 0;
    this.bytes = 0;
    this.#wakeDataWaiters();
  }

  close() {
    this.accepting = false;
    for (const waiter of this.waiters) {
      clearTimeout(waiter.timer);
      waiter.reject(protocolError("shutdown-in-progress", "queue closed while waiting for capacity"));
    }
    for (const shifter of this.shifters.splice(0)) shifter.resolve(null);
    this.waiters.length = 0;
    this.items.length = 0;
    this.bytes = 0;
    this.#wakeDataWaiters();
  }

  async *[Symbol.asyncIterator]() {
    for (;;) {
      const value = await this.shift();
      if (value === null) return;
      yield value;
    }
  }

  #fits(waiter) {
    return this.items.length < this.maxItems && this.bytes + waiter.size <= this.maxBytes;
  }

  #admit(waiter) {
    clearTimeout(waiter.timer);
    this.items.push({ value: waiter.value, size: waiter.size });
    this.bytes += waiter.size;
    waiter.resolve();
    this.#deliverToShifter();
    this.#wakeDataWaiters();
  }

  #deliverToShifter() {
    if (this.shifters.length === 0 || this.items.length === 0) return;
    const shifter = this.shifters.shift();
    const item = this.items.shift();
    this.bytes -= item.size;
    shifter.resolve(item.value);
    this.#drainWaiters();
  }

  #drainWaiters() {
    while (this.waiters.length > 0 && this.#fits(this.waiters[0])) {
      const waiter = this.waiters.shift();
      this.#admit(waiter);
    }
  }
}

module.exports = Object.freeze({
  PROTOCOL_VERSION,
  MAX_BINARY_BYTES,
  BASE64_MAX,
  ENVELOPE_MAX,
  MAX_FRAME_BYTES,
  MAX_QUEUE_FRAMES,
  MAX_QUEUE_BYTES,
  BridgeProtocolError,
  protocolError,
  bridgeError,
  connectFailure,
  invocationFailure,
  validateFrame,
  encodeFrame,
  decodeFrame,
  decodeBase64,
  FrameReader,
  FrameWriter,
  CorrelationMap,
  BoundedQueue,
  truncateUtf8,
});
