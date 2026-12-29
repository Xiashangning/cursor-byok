import assert from "node:assert/strict";
import fs from "node:fs";
import { EventEmitter } from "node:events";
import test from "node:test";
import { fileURLToPath } from "node:url";
import protocol from "../protocol.cjs";

const {
  BASE64_MAX,
  MAX_BINARY_BYTES,
  MAX_FRAME_BYTES,
  ENVELOPE_MAX,
  FrameReader,
  FrameWriter,
  CorrelationMap,
  BoundedQueue,
  bridgeError,
  decodeBase64,
  decodeFrame,
  encodeFrame,
  truncateUtf8,
  validateFrame,
} = protocol;

const lifecycleId = "11111111-1111-4111-8111-111111111111";
const fingerprint = "a".repeat(64);
const raw = Buffer.from("raw-agent-request", "utf8").toString("base64");

function runRequest(overrides = {}) {
  return {
    protocol_version: 2,
    type: "run_request",
    lifecycle_id: lifecycleId,
    correlation_id: 1,
    request_id: "request-1",
    session_id: "session-1",
    turn_id: "turn-1",
    data_base64: raw,
    model_selection: { kind: "local", id: "provider/model", parameters: {} },
    model_config_fingerprint: fingerprint,
    conversation_identity: {
      subagent_kind: null,
      parent_conversation_id: null,
      parent_tool_call_id: null,
    },
    workspace_override: null,
    switch_revision: null,
    generate_image_enabled: false,
    ...overrides,
  };
}

function hello(overrides = {}) {
  return {
    protocol_version: 2,
    type: "hello",
    lifecycle_id: lifecycleId,
    client_version: "3.27.22",
    target: "darwin-arm64",
    storage_dir: "/tmp/storage",
    data_dir: "/tmp/data",
    model_catalog_version: "1",
    node_version: process.versions.node,
    runtime_sha256: fingerprint,
    manifest_sha256: fingerprint,
    ...overrides,
  };
}

test("round-trips a run_request frame with binary bytes", () => {
  const frame = runRequest();
  const encoded = encodeFrame(frame, { direction: "R2N" });
  assert.equal(encoded.readUInt32BE(0), encoded.length - 4);
  assert.deepEqual(decodeFrame(encoded.subarray(4), { direction: "R2N" }), frame);
});

test("accepts a child root identity and rejects a root without parents", () => {
  const child = runRequest({
    conversation_identity: {
      subagent_kind: "generalPurpose",
      parent_conversation_id: "parent-session",
      parent_tool_call_id: "call-parent",
      root_conversation_id: "root-session",
    },
  });
  assert.doesNotThrow(() => validateFrame(child));
  assert.throws(
    () =>
      validateFrame(
        runRequest({
          conversation_identity: {
            subagent_kind: null,
            parent_conversation_id: null,
            parent_tool_call_id: null,
            root_conversation_id: "root-session",
          },
        }),
      ),
    /requires a child identity/,
  );
  assert.throws(
    () =>
      validateFrame(
        runRequest({
          conversation_identity: { ...child.conversation_identity, root_conversation_id: 7 },
        }),
      ),
    /conversation_identity.root_conversation_id/,
  );
});

test("rejects unknown, missing, null, wrong-typed, and prototype frame types", () => {
  assert.throws(() => validateFrame({ ...runRequest(), extra: 1 }), /unknown object field/);
  const missing = runRequest();
  delete missing.model_config_fingerprint;
  assert.throws(() => validateFrame(missing), /missing .*field/);
  assert.throws(() => validateFrame(runRequest({ model_selection: null })), /must not be null/);
  assert.throws(() => validateFrame(runRequest({ switch_revision: "1" })), /integer/);
  assert.throws(() => validateFrame(runRequest({ generate_image_enabled: 1 })), /must be boolean/);
  assert.throws(() => validateFrame(runRequest({ conversation_identity: { subagent_kind: "child" } })), /missing object field/);
  assert.throws(() => validateFrame({ ...runRequest(), type: "toString" }), /unknown frame type/);
  assert.throws(() => validateFrame({ ...runRequest(), type: "made-up" }), /unknown frame type/);
});

test("allows response_to only on response frames", () => {
  assert.throws(() => validateFrame({ ...runRequest(), response_to: 1 }), /unknown object field/);
  assert.throws(
    () =>
      validateFrame({
        protocol_version: 2,
        type: "error",
        lifecycle_id: lifecycleId,
        code: "x",
        message: "m",
        retry: "never",
        response_to: 1,
      }),
    /unknown object field/,
  );
});

test("enforces frame direction and hello field shapes", () => {
  const encoded = encodeFrame(hello());
  assert.throws(() => decodeFrame(encoded.subarray(4), { direction: "N2R" }), /not valid in direction/);
  validateFrame(hello(), { direction: "R2N" });
  assert.throws(() => validateFrame(hello({ protocol_version: true })), /unsupported value/);
  assert.throws(() => validateFrame(hello({ protocol_version: 1 })), /unsupported value/);
  assert.throws(() => validateFrame(hello({ runtime_sha256: "A".repeat(64) })), /64 lowercase hex/);
});

test("accepts exactly 64 MiB of canonical base64 and rejects one byte more", () => {
  const encoded = Buffer.alloc(MAX_BINARY_BYTES).toString("base64");
  assert.equal(encoded.length, BASE64_MAX);
  assert.equal(decodeBase64(encoded).length, MAX_BINARY_BYTES);
  assert.throws(() => decodeBase64(`${encoded}AAAA`), /exceeds 64 MiB/);
  assert.throws(() => decodeBase64("abc"), /multiple of 4/);
  assert.throws(() => decodeBase64("a==="), /not canonical/);
  assert.throws(() => decodeBase64("AB=="), /not canonical/);
});

test("accepts exactly 64 KiB of envelope and rejects one byte more", () => {
  const base = runRequest({ model_selection: { kind: "local", id: "m", parameters: { context: "" } } });
  const baseEnvelope = Buffer.byteLength(JSON.stringify(base), "utf8") - raw.length;
  const exact = runRequest({
    model_selection: { kind: "local", id: "m", parameters: { context: "x".repeat(ENVELOPE_MAX - baseEnvelope) } },
  });
  assert.equal(Buffer.byteLength(JSON.stringify(exact), "utf8") - raw.length, ENVELOPE_MAX);
  assert.ok(encodeFrame(exact).length > 4);
  assert.throws(() => encodeFrame({
    ...exact,
    model_selection: { kind: "local", id: "m", parameters: { context: "x".repeat(ENVELOPE_MAX - baseEnvelope + 1) } },
  }), /envelope exceeds 64 KiB/);
});

test("reads exact frames, returns null for a half frame, and fails EOF inside a frame", () => {
  const encoded = encodeFrame(runRequest());
  const reader = new FrameReader({ direction: "R2N" });
  reader.push(encoded.subarray(0, 2));
  assert.equal(reader.next(), null);
  reader.push(encoded.subarray(2, 10));
  assert.equal(reader.next(), null);
  reader.push(encoded.subarray(10));
  assert.equal(reader.next().type, "run_request");
  reader.end();
  reader.push(encoded.subarray(0, 5));
  assert.throws(() => reader.end(), /ended inside a frame/);
});

test("rejects zero and oversized declared frame lengths without allocating", () => {
  const zero = Buffer.alloc(4);
  const zeroReader = new FrameReader();
  zeroReader.push(zero);
  assert.throws(() => zeroReader.next(), /declared frame length is zero/);

  const oversized = Buffer.alloc(4);
  oversized.writeUInt32BE(MAX_FRAME_BYTES + 1, 0);
  const oversizedReader = new FrameReader();
  oversizedReader.push(oversized);
  assert.throws(() => oversizedReader.next(), /declared frame length exceeds/);
});

test("correlates one-shot and stream responses with kind checks", () => {
  const map = new CorrelationMap();
  let completed = null;
  const onceId = map.allocate();
  map.register(onceId, {
    requestType: "inference_run_request",
    expectedType: "inference_run_ready",
    mode: "once",
    resolve: (frame) => {
      completed = frame;
    },
    reject: () => {},
  });
  assert.throws(
    () => map.deliver(onceId, { type: "checkpoint_result" }),
    (error) => error.code === "unknown-response-id" && error.fatal,
  );
  assert.equal(map.deliver(onceId, { type: "inference_run_ready" }).status, "once");
  assert.deepEqual(completed, { type: "inference_run_ready" });
  assert.equal(map.deliver(onceId, { type: "inference_run_ready" }).status, "stale");

  const streamId = map.allocate();
  const frames = [];
  map.register(streamId, {
    requestType: "inference_invoke",
    expectedType: "inference_stream",
    mode: "stream",
    onFrame: (frame) => frames.push(frame),
    onEnd: () => frames.push("end"),
    onError: () => {},
  });
  assert.equal(map.deliver(streamId, { type: "inference_stream", end: false }).status, "stream");
  assert.equal(map.deliver(streamId, { type: "inference_stream", end: true }).status, "stream-end");
  assert.equal(frames.length, 3);
  assert.equal(map.deliver(streamId, { type: "inference_stream" }).status, "stale");

  const full = new CorrelationMap({ maxPending: 1 });
  full.register(full.allocate(), { mode: "once", expectedType: "x", resolve: () => {}, reject: () => {} });
  assert.throws(
    () => full.register(full.allocate(), { mode: "once", expectedType: "x", resolve: () => {}, reject: () => {} }),
    /too many pending responses/,
  );
});

test("bounded queue applies item, byte, timeout, and close limits", async () => {
  const queue = new BoundedQueue({ maxItems: 1, maxBytes: 100 });
  await queue.push("a", 10);
  let second = false;
  const pending = queue.push("b", 10).then(() => {
    second = true;
  });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(second, false);
  assert.equal(await queue.shift(), "a");
  await pending;
  assert.equal(await queue.shift(), "b");
  queue.close();
  assert.equal(await queue.shift(), null);
  await assert.rejects(queue.push("c", 1), (error) => error.code === "shutdown-in-progress");

  const timed = new BoundedQueue({ maxItems: 1, maxBytes: 100, timeoutMs: 20 });
  await timed.push("a", 10);
  await assert.rejects(timed.push("b", 10), (error) => error.code === "ipc-backpressure-timeout");
  timed.close();
});

class NeverDrain extends EventEmitter {
  write(_chunk, _callback) {
    return false;
  }
}

test("bounded write admission times out and enforces direction", async () => {
  const writer = new FrameWriter({ stream: new NeverDrain(), direction: "N2R", maxFrames: 1, timeoutMs: 20 });
  const ready = (manifest) => ({
    protocol_version: 2,
    type: "hello_ready",
    lifecycle_id: lifecycleId,
    client_version: "3.27.22",
    target: "darwin-arm64",
    manifest_sha256: manifest,
  });
  const first = writer.write(ready(fingerprint));
  await assert.rejects(
    writer.write(ready(fingerprint)),
    (error) => error.code === "ipc-backpressure-timeout",
  );
  writer.close();
  await assert.rejects(first, (error) => error.code === "shutdown-in-progress");

  const directional = new FrameWriter({ stream: new NeverDrain(), direction: "N2R", timeoutMs: 20 });
  await assert.rejects(directional.write(hello()), /not valid in direction/);
  directional.close();
});

test("enforces terminal, blob, tool, and switch result consistency", () => {
  const drained = { status: "drained", pending_exec_ids: [] };
  const turn = {
    protocol_version: 2,
    type: "turn_end",
    lifecycle_id: lifecycleId,
    request_id: "r",
    session_id: "s",
    turn_id: "t",
    event_id: "1",
    outcome: "completed",
    reason: "completed",
    drain: drained,
    usage: null,
    error: null,
  };
  validateFrame(turn);
  assert.throws(() => validateFrame({ ...turn, error: { code: "x", message: "m", retry: "never" } }), /do not agree/);
  assert.throws(() => validateFrame({ ...turn, outcome: "error", reason: "provider-failure" }), /do not agree/);
  validateFrame({ ...turn, outcome: "cancelled", reason: "user", error: { code: "request-cancelled", message: "x", retry: "never" } });
  validateFrame({ ...turn, drain: { status: "timeout", pending_exec_ids: [4] } });
  assert.throws(() => validateFrame({ ...turn, drain: { status: "timeout", pending_exec_ids: [] } }), /requires pending/);
  assert.throws(() => validateFrame({ ...turn, drain: { status: "drained", pending_exec_ids: [4] } }), /must not carry/);
  assert.throws(() => validateFrame({ ...turn, drain: { status: "timeout", pending_exec_ids: [4, 4] } }), /duplicate/);

  const admission = {
    protocol_version: 2,
    type: "turn_admission",
    lifecycle_id: lifecycleId,
    response_to: 1,
    request_id: "r",
    session_id: "s",
    turn_id: "t",
    status: "accepted",
    error: null,
  };
  validateFrame(admission);
  const rejected = { ...admission, status: "rejected", error: { code: "protocol-error", message: "bad", retry: "never" } };
  validateFrame(rejected);
  assert.throws(() => validateFrame({ ...admission, status: "rejected" }), /match its status/);
  assert.throws(() => validateFrame({ ...rejected, error: null }), /match its status/);

  const cancelAck = {
    protocol_version: 2,
    type: "turn_cancel_ack",
    lifecycle_id: lifecycleId,
    response_to: 2,
    request_id: "r",
    turn_id: "t",
    status: "already_settled",
  };
  validateFrame(cancelAck);
  assert.throws(() => validateFrame({ ...cancelAck, status: "later" }), /unsupported value/);

  const ack = {
    protocol_version: 2,
    type: "shutdown_ack",
    lifecycle_id: lifecycleId,
    response_to: 3,
    status: "clean",
    turns: [{ request_id: "r", turn_id: "t", settlement: "settled", drain_status: "drained" }],
    error: null,
  };
  validateFrame(ack);
  assert.throws(() => validateFrame({ ...ack, status: "closed" }), /unsupported value/);
  assert.throws(() => validateFrame({ ...ack, error: { code: "x", message: "m", retry: "never" } }), /do not agree/);
  const forced = { ...ack, status: "forced", error: { code: "x", message: "m", retry: "never" } };
  validateFrame(forced);
  assert.throws(() => validateFrame({ ...ack, turns: [{ ...ack.turns[0], drain_status: "timeout" }] }), /do not agree/);
  const unsettled = { ...ack, status: "failed", error: { code: "x", message: "m", retry: "never" },
    turns: [{ ...ack.turns[0], settlement: "unsettled", drain_status: "not_applicable" }] };
  validateFrame(unsettled);
  assert.throws(() => validateFrame({ ...ack, turns: [ack.turns[0], ack.turns[0]] }), /duplicate/);
  validateFrame({ ...ack, turns: [] });

  const cancel = {
    protocol_version: 2,
    type: "run_cancel",
    lifecycle_id: lifecycleId,
    correlation_id: 1,
    request_id: "r",
    turn_id: "t",
    reason: { code: "user", message: "cancel" },
  };
  validateFrame(cancel);
  assert.throws(
    () => validateFrame({ ...cancel, reason: { code: "model-switch", message: "switch" } }),
    /model-switch/,
  );
  const missingCancelCorrelation = { ...cancel };
  delete missingCancelCorrelation.correlation_id;
  assert.throws(() => validateFrame(missingCancelCorrelation), /missing .*field/);

  const blob = {
    protocol_version: 2,
    type: "checkpoint_blob",
    lifecycle_id: lifecycleId,
    hash: fingerprint,
    data_base64: "",
  };
  assert.throws(() => validateFrame(blob), /exactly one correlation/);
  validateFrame({ ...blob, correlation_id: 1 });
  assert.throws(() => validateFrame({ ...blob, correlation_id: 1, response_to: 1 }), /exactly one correlation/);

  const tool = {
    protocol_version: 2,
    type: "agent_tool_result",
    lifecycle_id: lifecycleId,
    response_to: 1,
    tool: "web_search",
    data_base64: null,
    error: null,
  };
  assert.throws(() => validateFrame(tool), /exactly one of data or error/);

  const finish = {
    protocol_version: 2,
    type: "inference_finish_result",
    lifecycle_id: lifecycleId,
    response_to: 1,
    inference_run_id: "run",
    status: "finished",
    cancelled_invocation_ids: ["b", "a"],
  };
  assert.throws(() => validateFrame(finish), /sorted and unique/);
  validateFrame({ ...finish, cancelled_invocation_ids: ["a", "b"] });

  validateFrame({
    protocol_version: 2,
    type: "inference_finish",
    lifecycle_id: lifecycleId,
    correlation_id: 2,
    inference_run_id: "run",
    data_base64: raw,
  });
});

test("maps checkpoint results without a history comparison status", () => {
  const base = {
    protocol_version: 2,
    type: "checkpoint_result",
    lifecycle_id: lifecycleId,
    response_to: 1,
    request_id: "r",
    switch_id: "s",
    switch_revision: 1,
    mode: "export_latest",
    session_id: "session-1",
    last_event_id: "2",
    error: null,
    data_base64: "",
  };
  validateFrame(base);
  validateFrame({ ...base, mode: "reconcile_client" });
  assert.throws(() => validateFrame({ ...base, status: "ready" }));
  const error = { code: "checkpoint-invalid", message: "bad", retry: "explicit-model" };
  validateFrame({ ...base, mode: "reconcile_client", session_id: null, error });
  assert.throws(() => validateFrame({ ...base, session_id: null }));
  assert.throws(() => validateFrame({ ...base, error }));
});

test("requires complete reconcile barrier inputs and export identity", () => {
  const exportFrame = {
    protocol_version: 2,
    type: "checkpoint_barrier",
    lifecycle_id: lifecycleId,
    correlation_id: 1,
    request_id: "r",
    session_id: "session-1",
    turn_id: "t",
    switch_id: "s",
    switch_revision: 1,
    mode: "export_latest",
    expected_cancellation: null,
  };
  validateFrame(exportFrame);
  assert.throws(() => validateFrame({ ...exportFrame, session_id: null }), /requires a session id/);
  assert.throws(() => validateFrame({ ...exportFrame, turn_id: null }), /request and turn ids/);

  const reconcile = {
    ...exportFrame,
    mode: "reconcile_client",
    turn_id: null,
    expected_cancellation: { switch_id: "s", request_id: "old", turn_id: "old-turn", reason: "model-switch" },
    data_base64: "",
    model_selection: { kind: "local", id: "m", parameters: {} },
    model_config_fingerprint: fingerprint,
    conversation_identity: { subagent_kind: null, parent_conversation_id: null, parent_tool_call_id: null },
    workspace_override: null,
    allow_create: true,
  };
  validateFrame(reconcile);
  assert.throws(() => validateFrame({ ...reconcile, expected_cancellation: null }), /requires expected_cancellation/);
  const missing = { ...reconcile };
  delete missing.data_base64;
  assert.throws(() => validateFrame(missing), /missing frame field: data_base64/);
  assert.throws(
    () => validateFrame({ ...reconcile, model_selection: { kind: "official", model: "o" } }),
    /local model selection/,
  );
});

test("accepts only model-switch for finish_model_switch reasons", () => {
  const frame = {
    protocol_version: 2,
    type: "finish_model_switch",
    lifecycle_id: lifecycleId,
    correlation_id: 1,
    switch_id: "s",
    switch_revision: 1,
    request_id: "r",
    turn_id: "t",
    reason: { code: "model-switch", message: "switch" },
  };
  validateFrame(frame);
  assert.throws(
    () => validateFrame({ ...frame, reason: { code: "user", message: "cancel" } }),
    /must be model-switch/,
  );
});

test("truncates error messages on UTF-8 boundaries", () => {
  const message = "中".repeat(2000);
  assert.ok(Buffer.byteLength(message, "utf8") > 4096);
  const error = bridgeError("protocol-error", message);
  assert.ok(Buffer.byteLength(error.message, "utf8") <= 4096);
  assert.ok(!error.message.includes("\uFFFD"));
  assert.equal(truncateUtf8("abc", 2), "ab");
  assert.equal(truncateUtf8("中文", 4), "中");
});

test("fails pending consumers when a stream queue fails", async () => {
  const queue = new BoundedQueue();
  const pending = queue.shift();
  queue.fail(Object.assign(new Error("stream failed"), { code: "protocol-error" }));
  await assert.rejects(pending, /stream failed/);
  await assert.rejects(queue.shift(), /stream failed/);
  await assert.rejects(queue.push("late", 1), /stream failed/);
});

test("serialized hosted errors keep their message and protobuf details", () => {
  const error = { code: "permission_denied", message: "access denied", retry: "never",
    details: [{ type: "test.ErrorInfo", value: "CAI=" }] };
  assert.deepEqual(protocol.connectFailure(error), error);
});

test("cross-side protocol v2 fixture accepts valid frames and rejects invalid frames", () => {
  const fixturePath = fileURLToPath(new URL("./fixtures/protocol-v2-frames.json", import.meta.url));
  const fixture = JSON.parse(fs.readFileSync(fixturePath, "utf8"));
  assert.equal(new Set(fixture.valid.map((entry) => entry.frame.type)).size, 31);
  for (const entry of fixture.valid) {
    const encoded = encodeFrame(entry.frame, { direction: entry.direction });
    assert.deepEqual(
      decodeFrame(encoded.subarray(4), { direction: entry.direction }),
      entry.frame,
      entry.name,
    );
  }
  for (const entry of fixture.invalid) {
    assert.throws(() => validateFrame(entry.frame, { direction: entry.direction }), entry.name);
  }
});
