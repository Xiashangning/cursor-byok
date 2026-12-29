import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { PassThrough, Readable } from "node:stream";
import { createRequire } from "node:module";
import test from "node:test";
import main from "../main.cjs";
import protocol from "../protocol.cjs";
import host from "../transport.cjs";
import storage from "../storage.cjs";
import run from "../run.cjs";
import turn from "../turn.cjs";

const { createBridge, createBridgeApplication, assertInheritedLock } = main;
const { FrameReader, encodeFrame, protocolError } = protocol;
const { createTransportApplication } = host;
const { createHostStorage } = storage;
const { createRunService } = run;
const { createTurnOwner } = turn;
const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");
const { createInferenceBridge } = require("../inference.cjs");
const { createRuntimeInferenceClient } = require("../entrypoint.cjs");

const lifecycleId = "22222222-2222-4222-8222-222222222222";
const otherLifecycle = "33333333-3333-4333-8333-333333333333";
const fingerprint = "c".repeat(64);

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

function runRequest(overrides = {}) {
  return {
    protocol_version: 2,
    type: "run_request",
    lifecycle_id: lifecycleId,
    correlation_id: 1,
    request_id: "request-1",
    session_id: "session-1",
    turn_id: "turn-1",
    data_base64: Buffer.from("raw").toString("base64"),
    model_selection: { kind: "local", id: "m", parameters: {} },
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

function barrier(overrides = {}) {
  return {
    protocol_version: 2,
    type: "checkpoint_barrier",
    lifecycle_id: lifecycleId,
    correlation_id: 1,
    request_id: "request-1",
    session_id: "session-1",
    turn_id: "turn-1",
    switch_id: "switch-1",
    switch_revision: 1,
    mode: "export_latest",
    expected_cancellation: null,
    ...overrides,
  };
}

function recordingApplication(overrides = {}) {
  const calls = [];
  const state = { io: null, active: false };
  const app = {
    target: "darwin-arm64",
    manifestSha256: fingerprint,
    runtimeSha256: fingerprint,
    run: {
      startTurn: async (frame, io) => {
        calls.push(["startTurn", frame.turn_id]);
        state.io = io;
        state.active = true;
        await overrides.startTurn?.(frame, io, state);
      },
      pushClientMessage: async (frame, io) => {
        calls.push(["pushClientMessage", frame.turn_id]);
        await overrides.pushClientMessage?.(frame, io, state);
      },
      cancelRun: async (frame, io) => {
        calls.push(["cancelRun", frame.turn_id]);
        await overrides.cancelRun?.(frame, io, state);
      },
      close: async () => {
        calls.push(["run.close"]);
        if (state.active && state.io) {
          state.active = false;
          await state.io.send("turn_end", {
            request_id: "request-1",
            session_id: "session-1",
            turn_id: "turn-1",
            event_id: "2",
            outcome: "cancelled",
            reason: "shutdown",
            drain: { status: "drained", pending_exec_ids: [] },
            usage: null,
            error: { code: "request-cancelled", message: "shutdown", retry: "never" },
          });
          return { turns: [{ request_id: "request-1", turn_id: "turn-1", settlement: "settled", drain_status: "drained" }] };
        }
      },
    },
    host: {
      checkpointBarrier: async (frame, io) => {
        calls.push(["checkpointBarrier", frame.switch_id]);
        await overrides.checkpointBarrier?.(frame, io, state);
      },
      finishModelSwitch: async (frame, io) => {
        calls.push(["finishModelSwitch", frame.switch_id]);
        await overrides.finishModelSwitch?.(frame, io, state);
      },
      closeLifecycle: async () => calls.push(["host.closeLifecycle"]),
    },
    inference: {
      handleHeartbeat: async () => calls.push(["inference.heartbeat"]),
      closeLifecycle: async () => calls.push(["inference.closeLifecycle"]),
    },
    close: async () => calls.push(["close"]),
  };
  return { app: createBridgeApplication(app), calls, state };
}

function collectFrames(chunks) {
  const reader = new FrameReader();
  const frames = [];
  for (const chunk of chunks) {
    reader.push(chunk);
    for (;;) {
      const frame = reader.next();
      if (frame === null) break;
      frames.push(frame);
    }
  }
  return frames;
}

async function runBridge(app, frameBuffers, options = {}) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-main-test-"));
  const lockPath = path.join(directory, "local-loop.lock");
  fs.writeFileSync(lockPath, "");
  const fd = fs.openSync(lockPath, "r");
  const stats = fs.fstatSync(fd);
  const output = new PassThrough();
  const chunks = [];
  output.on("data", (chunk) => chunks.push(chunk));
  const logs = [];
  const bridge = createBridge({
    application: app,
    lifecycleId,
    lock: { fd, dev: String(stats.dev), ino: String(stats.ino) },
    input: Readable.from(frameBuffers),
    output,
    logger: (line) => logs.push(line),
    ...options,
  });
  const code = await bridge.run();
  await new Promise((resolve) => output.end(resolve));
  fs.closeSync(fd);
  fs.rmSync(directory, { recursive: true, force: true });
  return { code, frames: collectFrames(chunks), logs };
}

async function startBridge(app, options = {}) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-main-stream-"));
  const lockPath = path.join(directory, "local-loop.lock");
  fs.writeFileSync(lockPath, "");
  const fd = fs.openSync(lockPath, "r");
  const stats = fs.fstatSync(fd);
  const input = options.input ?? new PassThrough();
  const output = new PassThrough();
  const chunks = [];
  const frames = [];
  const waiters = [];
  const reader = new FrameReader();
  output.on("data", (chunk) => {
    chunks.push(chunk);
    reader.push(chunk);
    for (;;) {
      const frame = reader.next();
      if (frame === null) break;
      frames.push(frame);
      for (const waiter of [...waiters]) {
        if (waiter.type === frame.type) {
          waiters.splice(waiters.indexOf(waiter), 1);
          waiter.resolve(frame);
        }
      }
    }
  });
  const logs = [];
  const bridge = createBridge({
    application: app,
    lifecycleId,
    lock: { fd, dev: String(stats.dev), ino: String(stats.ino) },
    input,
    output,
    logger: (line) => logs.push(line),
    ...options,
  });
  const done = bridge.run();
  return {
    input,
    logs,
    write: (frame) => input.write(encodeFrame(frame)),
    end: () => input.end(),
    frames: () => [...frames],
    waitFor(type, timeoutMs = 5000) {
      const existing = frames.find((frame) => frame.type === type);
      if (existing) return Promise.resolve(existing);
      return new Promise((resolve, reject) => {
        let entry;
        const timer = setTimeout(() => {
          const index = waiters.indexOf(entry);
          if (index >= 0) waiters.splice(index, 1);
          reject(new Error(`timed out waiting for frame ${type}`));
        }, timeoutMs);
        entry = {
          type,
          resolve: (frame) => {
            clearTimeout(timer);
            resolve(frame);
          },
        };
        waiters.push(entry);
      });
    },
    async finish() {
      const code = await done;
      if (!input.destroyed) input.end();
      await new Promise((resolve) => output.end(resolve));
      fs.closeSync(fd);
      fs.rmSync(directory, { recursive: true, force: true });
      return { code, frames: [...frames], logs };
    },
  };
}

function shutdownFrame(lifecycle = lifecycleId) {
  return {
    protocol_version: 2,
    type: "shutdown",
    lifecycle_id: lifecycle,
    correlation_id: 1,
    reason: { code: "shutdown", message: "test" },
  };
}

function pendingInput() {
  const queue = [];
  const waiters = [];
  let ended = false;
  return {
    write(chunk) {
      const waiter = waiters.shift();
      if (waiter) waiter({ done: false, value: chunk });
      else queue.push(chunk);
      return true;
    },
    end() {
      ended = true;
      for (const waiter of waiters.splice(0)) waiter({ done: true, value: undefined });
    },
    [Symbol.asyncIterator]() {
      return {
        next() {
          if (queue.length > 0) return Promise.resolve({ done: false, value: queue.shift() });
          if (ended) return Promise.resolve({ done: true, value: undefined });
          return new Promise((resolve) => waiters.push(resolve));
        },
        // Leave a pending read unsettled so only the bridge's fatal path can wake it.
        return() {
          return Promise.resolve({ done: true, value: undefined });
        },
      };
    },
  };
}

function peerError(correlationId, overrides = {}) {
  return {
    protocol_version: 2,
    type: "error",
    lifecycle_id: lifecycleId,
    correlation_id: correlationId,
    code: "unsupported-tool",
    message: "no web search",
    retry: "never",
    ...overrides,
  };
}

test("performs hello/hello_ready, dispatches run_request, and closes on EOF", async () => {
  const { app, calls } = recordingApplication();
  const { code, frames } = await runBridge(app, [encodeFrame(hello()), encodeFrame(runRequest())]);
  assert.equal(code, 0);
  assert.deepEqual(frames.map((frame) => frame.type), ["hello_ready", "turn_end"]);
  assert.deepEqual(calls, [
    ["startTurn", "turn-1"],
    ["run.close"],
    ["host.closeLifecycle"],
    ["inference.closeLifecycle"],
    ["close"],
  ]);
});

test("settles an active turn before shutdown_ack", async () => {
  const { app } = recordingApplication();
  const { code, frames } = await runBridge(app, [
    encodeFrame(hello()),
    encodeFrame(runRequest()),
    encodeFrame({
      protocol_version: 2,
      type: "shutdown",
      lifecycle_id: lifecycleId,
      correlation_id: 1,
      reason: { code: "shutdown", message: "test" },
    }),
  ]);
  assert.equal(code, 0);
  assert.deepEqual(frames.map((frame) => frame.type), ["hello_ready", "turn_end", "shutdown_ack"]);
  const ack = frames.at(-1);
  assert.equal(ack.status, "clean");
  assert.equal(ack.error, null);
  assert.deepEqual(ack.turns, [
    { request_id: "request-1", turn_id: "turn-1", settlement: "settled", drain_status: "drained" },
  ]);
});

function shutdownApplication({ turns = [], closeError = null } = {}) {
  return createBridgeApplication({
    target: "darwin-arm64",
    manifestSha256: fingerprint,
    runtimeSha256: fingerprint,
    run: {
      startTurn: async () => {},
      pushClientMessage: async () => {},
      cancelRun: async () => {},
      close: async () => {
        if (closeError) throw closeError;
        return { turns, error: null };
      },
    },
    host: {
      checkpointBarrier: async () => {},
      finishModelSwitch: async () => {},
      closeLifecycle: async () => {},
    },
    inference: { handleHeartbeat: async () => {}, closeLifecycle: async () => {} },
    close: async () => {},
  });
}

test("shutdown_ack reports forced and failed outcomes explicitly", async () => {
  const turn = (overrides) => ({
    request_id: "request-1",
    turn_id: "turn-1",
    settlement: "settled",
    drain_status: "drained",
    ...overrides,
  });
  const cases = [
    {
      name: "forced drain timeout",
      turns: [turn({ drain_status: "timeout" })],
      status: "forced",
      code: "exec-drain-timeout",
      exit: 0,
    },
    {
      name: "forced disconnect",
      turns: [turn({ drain_status: "disconnected" })],
      status: "forced",
      code: "client-disconnected",
      exit: 0,
    },
    {
      name: "failed unsettled",
      turns: [turn({ settlement: "unsettled", drain_status: "not_applicable" })],
      status: "failed",
      code: "protocol-error",
      exit: 1,
    },
    {
      name: "failed close",
      closeError: protocolError("local-loop-unavailable", "close failed", { retry: "new-request" }),
      status: "failed",
      code: "local-loop-unavailable",
      retry: "new-request",
      exit: 1,
    },
  ];
  for (const entry of cases) {
    const { code, frames } = await runBridge(
      shutdownApplication({ turns: entry.turns, closeError: entry.closeError }),
      [encodeFrame(hello()), encodeFrame(shutdownFrame())],
    );
    assert.equal(code, entry.exit, entry.name);
    const ack = frames.find((frame) => frame.type === "shutdown_ack");
    assert.ok(ack, entry.name);
    assert.equal(ack.status, entry.status, entry.name);
    assert.equal(ack.error.code, entry.code, entry.name);
    assert.equal(ack.error.retry, entry.retry ?? "never", entry.name);
    assert.deepEqual(ack.turns, entry.turns ?? [], entry.name);
  }
});

test("rejects a non-hello first frame with protocol-error", async () => {
  const { app } = recordingApplication();
  const { code, frames } = await runBridge(app, [encodeFrame(runRequest())]);
  assert.equal(code, 1);
  assert.equal(frames[0].type, "error");
  assert.equal(frames[0].code, "protocol-error");
});

test("rejects a protocol v1 hello fatally with no fallback", async () => {
  const { app, calls } = recordingApplication();
  const rawFrame = (frame) => {
    const body = Buffer.from(JSON.stringify(frame), "utf8");
    const header = Buffer.alloc(4);
    header.writeUInt32BE(body.length, 0);
    return Buffer.concat([header, body]);
  };
  const { code, frames } = await runBridge(app, [
    rawFrame({ ...hello(), protocol_version: 1 }),
    rawFrame({ ...runRequest(), protocol_version: 1 }),
  ]);
  assert.equal(code, 1);
  assert.equal(frames[0].type, "error");
  assert.equal(frames[0].code, "frame-decode-error");
  assert.equal(frames.some((frame) => frame.type === "hello_ready"), false);
  assert.equal(calls.some(([name]) => name === "startTurn"), false);
});

test("drops frames from another lifecycle without an error frame", async () => {
  const { app, calls } = recordingApplication();
  const { code, frames } = await runBridge(app, [
    encodeFrame(hello()),
    encodeFrame(runRequest({ lifecycle_id: otherLifecycle })),
  ]);
  assert.equal(code, 0);
  assert.deepEqual(frames.map((frame) => frame.type), ["hello_ready"]);
  assert.equal(calls.filter((call) => call[0] === "startTurn").length, 0);
});

test("reports an unknown frame and keeps the lifecycle alive", async () => {
  const { app } = recordingApplication();
  const unknown = Buffer.from(JSON.stringify({ ...runRequest(), type: "not-a-frame" }), "utf8");
  const header = Buffer.alloc(4);
  header.writeUInt32BE(unknown.length, 0);
  const { code, frames } = await runBridge(app, [
    encodeFrame(hello()),
    Buffer.concat([header, unknown]),
    encodeFrame({
      protocol_version: 2,
      type: "shutdown",
      lifecycle_id: lifecycleId,
      correlation_id: 1,
      reason: { code: "shutdown", message: "test" },
    }),
  ]);
  assert.equal(code, 0);
  assert.deepEqual(frames.map((frame) => frame.type), ["hello_ready", "error", "shutdown_ack"]);
  assert.equal(frames[1].code, "unknown-frame");
});

test("fails the lifecycle on malformed JSON and half-frame EOF", async () => {
  const malformed = Buffer.from([0, 0, 0, 4, 0x7b, 0x7b, 0x7b, 0x7b]);
  const first = await runBridge(recordingApplication().app, [encodeFrame(hello()), malformed]);
  assert.equal(first.code, 1);
  assert.equal(first.frames.at(-1).code, "frame-decode-error");

  const encoded = encodeFrame(hello());
  const second = await runBridge(recordingApplication().app, [encoded, encoded.subarray(0, 6)]);
  assert.equal(second.code, 1);
  assert.equal(second.frames.at(-1).code, "ipc-eof");
});

test("continues reading a checkpoint blob response while a barrier handler waits", async () => {
  let barrierDone = 0;
  const { app } = recordingApplication({
    checkpointBarrier: async (frame, io) => {
      const result = await io.request(
        "checkpoint_blob",
        { hash: "b".repeat(64), data_base64: "" },
        { expectedType: "checkpoint_blob" },
      );
      barrierDone += 1;
      await io.send("checkpoint_result", {
        response_to: frame.correlation_id,
        request_id: frame.request_id,
        switch_id: frame.switch_id,
        switch_revision: frame.switch_revision,
        mode: frame.mode,
        session_id: frame.session_id,
        last_event_id: null,
        error: null,
        data_base64: result.data_base64,
      });
    },
  });
  const { code, frames } = await runBridge(app, [
    encodeFrame(hello()),
    encodeFrame(barrier()),
    encodeFrame({
      protocol_version: 2,
      type: "checkpoint_blob",
      lifecycle_id: lifecycleId,
      response_to: 1,
      hash: "b".repeat(64),
      data_base64: "",
    }),
  ]);
  assert.equal(code, 0);
  assert.equal(barrierDone, 1);
  assert.deepEqual(frames.map((frame) => frame.type), ["hello_ready", "checkpoint_blob", "checkpoint_result"]);
  assert.equal(frames[2].status, undefined);
});

test("drops a duplicate one-shot response instead of dispatching it twice", async () => {
  let barrierDone = 0;
  const { app } = recordingApplication({
    checkpointBarrier: async (frame, io) => {
      await io.request(
        "checkpoint_blob",
        { hash: "b".repeat(64), data_base64: "" },
        { expectedType: "checkpoint_blob" },
      );
      barrierDone += 1;
      await io.send("checkpoint_result", {
        response_to: frame.correlation_id,
        request_id: frame.request_id,
        switch_id: frame.switch_id,
        switch_revision: frame.switch_revision,
        mode: frame.mode,
        session_id: frame.session_id,
        last_event_id: null,
        error: null,
        data_base64: "",
      });
    },
  });
  const blob = {
    protocol_version: 2,
    type: "checkpoint_blob",
    lifecycle_id: lifecycleId,
    response_to: 1,
    hash: "b".repeat(64),
    data_base64: "",
  };
  const { code, frames } = await runBridge(app, [
    encodeFrame(hello()),
    encodeFrame(barrier()),
    encodeFrame(blob),
    encodeFrame(blob),
  ]);
  assert.equal(code, 0);
  assert.equal(barrierDone, 1);
  assert.equal(frames.filter((frame) => frame.type === "checkpoint_result").length, 1);
});

test("isolates a stale handler error and continues", async () => {
  const { app, calls } = recordingApplication({
    pushClientMessage: async () => {
      throw protocolError("stale-request", "late client message");
    },
  });
  const { code, frames } = await runBridge(app, [
    encodeFrame(hello()),
    encodeFrame(runRequest()),
    encodeFrame({
      protocol_version: 2,
      type: "client_message",
      lifecycle_id: lifecycleId,
      request_id: "old-request",
      session_id: "session-1",
      turn_id: "old-turn",
      data_base64: "",
    }),
    encodeFrame({
      protocol_version: 2,
      type: "shutdown",
      lifecycle_id: lifecycleId,
      correlation_id: 1,
      reason: { code: "shutdown", message: "test" },
    }),
  ]);
  assert.equal(code, 0);
  assert.deepEqual(frames.map((frame) => frame.type), ["hello_ready", "error", "turn_end", "shutdown_ack"]);
  assert.equal(frames[1].code, "stale-request");
  assert.ok(calls.some((call) => call[0] === "close"));
});

test("isolates a checkpoint-invalid barrier failure and continues", async () => {
  const { app } = recordingApplication({
    checkpointBarrier: async () => {
      throw protocolError("checkpoint-invalid", "bad history");
    },
  });
  const { code, frames } = await runBridge(app, [
    encodeFrame(hello()),
    encodeFrame(barrier()),
    encodeFrame({
      protocol_version: 2,
      type: "shutdown",
      lifecycle_id: lifecycleId,
      correlation_id: 1,
      reason: { code: "shutdown", message: "test" },
    }),
  ]);
  assert.equal(code, 0);
  assert.deepEqual(frames.map((frame) => frame.type), ["hello_ready", "error", "shutdown_ack"]);
  assert.equal(frames[1].code, "checkpoint-invalid");
});

test("routes an agent_tool_result back to a waiting run handler", async () => {
  let toolResult = null;
  const { app } = recordingApplication({
    startTurn: async (_frame, io) => {
      const result = await io.request(
        "agent_tool_request",
        { tool: "web_search", data_base64: Buffer.from("q").toString("base64") },
        { expectedType: "agent_tool_result" },
      );
      toolResult = result;
    },
  });
  const { code, frames } = await runBridge(app, [
    encodeFrame(hello()),
    encodeFrame(runRequest()),
    encodeFrame({
      protocol_version: 2,
      type: "agent_tool_result",
      lifecycle_id: lifecycleId,
      response_to: 1,
      tool: "web_search",
      data_base64: Buffer.from("result").toString("base64"),
      error: null,
    }),
  ]);
  assert.equal(code, 0);
  assert.equal(toolResult.data_base64, Buffer.from("result").toString("base64"));
  assert.deepEqual(
    frames.filter((frame) => frame.type !== "turn_end").map((frame) => frame.type),
    ["hello_ready", "agent_tool_request"],
  );
});

test("dispatches switch and inference heartbeat frames", async () => {
  const { app, calls } = recordingApplication();
  const { code } = await runBridge(app, [
    encodeFrame(hello()),
    encodeFrame({
      protocol_version: 2,
      type: "finish_model_switch",
      lifecycle_id: lifecycleId,
      correlation_id: 2,
      switch_id: "switch-1",
      switch_revision: 1,
      request_id: "request-1",
      turn_id: "turn-1",
      reason: { code: "model-switch", message: "switch" },
    }),
    encodeFrame({
      protocol_version: 2,
      type: "inference_heartbeat",
      lifecycle_id: lifecycleId,
      inference_run_id: "run-1",
    }),
  ]);
  assert.equal(code, 0);
  assert.ok(calls.some((call) => call[0] === "finishModelSwitch"));
  assert.ok(calls.some((call) => call[0] === "inference.heartbeat"));
});

test("requires a matching lock descriptor and hello hashes", async () => {
  const { app } = recordingApplication();
  assert.throws(
    () =>
      createBridge({
        application: app,
        lifecycleId,
        input: Readable.from([]),
        output: new PassThrough(),
        logger: () => {},
      }),
    /lock descriptor/,
  );
  const mismatch = await runBridge(app, [encodeFrame(hello({ runtime_sha256: "d".repeat(64) }))]);
  assert.equal(mismatch.code, 1);
  assert.equal(mismatch.frames.at(-1).code, "protocol-error");
});

test("keeps console output out of the frame stream", async () => {
  const { app } = recordingApplication({
    startTurn: async () => {
      console.log("library noise");
      console.info("more noise");
    },
  });
  const originalWrite = process.stderr.write;
  const stderr = [];
  process.stderr.write = (chunk) => {
    stderr.push(String(chunk));
    return true;
  };
  try {
    const { code, frames } = await runBridge(app, [encodeFrame(hello()), encodeFrame(runRequest())]);
    assert.equal(code, 0);
    assert.equal(frames.some((frame) => JSON.stringify(frame).includes("noise")), false);
    assert.ok(stderr.join("").includes("library noise"));
  } finally {
    process.stderr.write = originalWrite;
  }
});

test("validates the inherited lock descriptor", () => {
  assert.throws(() => assertInheritedLock(-1), /missing inherited/);
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-lock-main-"));
  const lockPath = path.join(directory, "local-loop.lock");
  fs.writeFileSync(lockPath, "");
  const fd = fs.openSync(lockPath, "r");
  try {
    const identity = assertInheritedLock(fd);
    assert.throws(() => assertInheritedLock(fd, { dev: identity.dev, ino: `${identity.ino}1` }), /does not match/);
  } finally {
    fs.closeSync(fd);
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

function inferenceClientMessage(kind, invocationId) {
  const value = kind === "invokeModel"
    ? new runtime.RunInferenceInvokeModel({
        invocationId,
        request: new runtime.InferenceStreamRequest(),
      })
    : new runtime.RunInferenceCancelInvocation({ invocationId });
  return new runtime.RunInferenceClientMessage({ message: { case: kind, value } });
}

function runtimeInferenceFor(io) {
  const run = {
    lifecycleId,
    inferenceRunId: "run-1",
    sessionId: "session-1",
    requestId: "request-1",
  };
  const inference = createInferenceBridge({
    transport: {
      request: (type, fields, options) => io.request(type, fields, options),
      stream: (type, fields, signal, options) => io.openStream(type, fields, { ...options, signal }),
    },
  });
  const client = createRuntimeInferenceClient({
    inference,
    turnContext: { getStore: () => ({ run, context: {} }) },
  });
  return { client, inference, run };
}

test("settles a correlated peer error and keeps the lifecycle alive", async () => {
  const events = [];
  const settled = Promise.withResolvers();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      try {
        await io.request(
          "agent_tool_request",
          { tool: "web_search", data_base64: Buffer.from("q").toString("base64") },
          { expectedType: "agent_tool_result" },
        );
        events.push(["result"]);
      } catch (error) {
        events.push([error.code, error.retry]);
      }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("agent_tool_request");
  bridge.write(peerError(1));
  await settled.promise;
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(events, [["unsupported-tool", "never"]]);
  assert.deepEqual(frames.map((frame) => frame.type), ["hello_ready", "agent_tool_request", "shutdown_ack"]);
});

test("times out a request with the configured non-fatal error and continues", async () => {
  const events = [];
  const settled = Promise.withResolvers();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      try {
        await io.request(
          "checkpoint_blob",
          { hash: "b".repeat(64), data_base64: "" },
          {
            expectedType: "checkpoint_blob",
            timeoutMs: 25,
            timeout: { code: "checkpoint-blob-timeout", retry: "new-request" },
          },
        );
      } catch (error) {
        events.push([error.code, error.retry, error.fatal]);
      }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("checkpoint_blob");
  await settled.promise;
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(events, [["checkpoint-blob-timeout", "new-request", false]]);
  assert.equal(frames.some((frame) => frame.type === "error"), false);
  assert.equal(frames.at(-1).type, "shutdown_ack");
});

test("delivers every inference stream chunk before closing on end and ignores late duplicates", async () => {
  const chunks = [];
  const streamDone = Promise.withResolvers();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      const stream = io.openStream(
        "inference_invoke",
        {
          inference_run_id: "run-1",
          wire_invocation_id: "wire-1",
          data_base64: "",
        },
        { expectedType: "inference_stream" },
      );
      for await (const frame of stream) chunks.push(Buffer.from(frame.data_base64, "base64").toString());
      state.active = false;
      streamDone.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("inference_invoke");
  for (const [index, end] of [[1, false], [2, false], [3, true]]) {
    bridge.write({
      protocol_version: 2,
      type: "inference_stream",
      lifecycle_id: lifecycleId,
      response_to: 1,
      inference_run_id: "run-1",
      wire_invocation_id: "wire-1",
      data_base64: Buffer.from(`chunk-${index}`).toString("base64"),
      end,
    });
  }
  await streamDone.promise;
  bridge.write({
    protocol_version: 2,
    type: "inference_stream",
    lifecycle_id: lifecycleId,
    response_to: 1,
    inference_run_id: "run-1",
    wire_invocation_id: "wire-1",
    data_base64: Buffer.from("chunk-late").toString("base64"),
    end: false,
  });
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(chunks, ["chunk-1", "chunk-2", "chunk-3"]);
  assert.equal(frames.some((frame) => frame.type === "error"), false);
});

test("fails an inference stream on a correlated error without killing the lifecycle", async () => {
  const events = [];
  const settled = Promise.withResolvers();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      const stream = io.openStream(
        "inference_invoke",
        { inference_run_id: "run-1", wire_invocation_id: "wire-1", data_base64: "" },
        { expectedType: "inference_stream" },
      );
      try {
        for await (const _frame of stream) {
          // drain until the peer error closes the stream
        }
        events.push(["ended"]);
      } catch (error) {
        events.push([error.code, error.retry]);
      }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("inference_invoke");
  bridge.write({
    protocol_version: 2,
    type: "inference_stream",
    lifecycle_id: lifecycleId,
    response_to: 1,
    inference_run_id: "run-1",
    wire_invocation_id: "wire-1",
    data_base64: Buffer.from("chunk-1").toString("base64"),
    end: false,
  });
  bridge.write(peerError(1, { code: "invocation-not-found", message: "gone" }));
  await settled.promise;
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(events, [["invocation-not-found", "never"]]);
  assert.equal(frames.some((frame) => frame.type === "error"), false);
  assert.equal(frames.at(-1).type, "shutdown_ack");
});

test("cancels an inference stream while it waits for a frame", async () => {
  const events = [];
  const settled = Promise.withResolvers();
  const controller = new AbortController();
  let stream;
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      stream = io.openStream(
        "inference_invoke",
        { inference_run_id: "run-1", wire_invocation_id: "wire-1", data_base64: "" },
        { expectedType: "inference_stream", signal: controller.signal },
      );
      try {
        for await (const _frame of stream) {
          // wait until abort settles the stream
        }
        events.push(["ended"]);
      } catch (error) {
        events.push([error.code, error.retry]);
      }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("inference_invoke");
  controller.abort();
  await new Promise((resolve) => setImmediate(resolve));
  const eventsAfterAbort = events.map((event) => [...event]);
  if (events.length === 0) stream.close("test cleanup");
  await settled.promise;
  bridge.write(shutdownFrame());
  const { code } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(eventsAfterAbort, [["request-cancelled", "never"]]);
  assert.deepEqual(events, [["request-cancelled", "never"]]);
});

test("drops a late inference response after stream cancellation", async () => {
  const events = [];
  const settled = Promise.withResolvers();
  const controller = new AbortController();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      const stream = io.openStream(
        "inference_invoke",
        { inference_run_id: "run-1", wire_invocation_id: "wire-1", data_base64: "" },
        { expectedType: "inference_stream", signal: controller.signal },
      );
      try {
        for await (const _frame of stream) {
          // a late frame must not revive the cancelled stream
        }
        events.push(["ended"]);
      } catch (error) {
        events.push([error.code, error.retry]);
      }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("inference_invoke");
  controller.abort();
  bridge.write({
    protocol_version: 2,
    type: "inference_stream",
    lifecycle_id: lifecycleId,
    response_to: 1,
    inference_run_id: "run-1",
    wire_invocation_id: "wire-1",
    data_base64: Buffer.from("late").toString("base64"),
    end: true,
  });
  await settled.promise;
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(events, [["request-cancelled", "never"]]);
  assert.equal(frames.some((frame) => frame.type === "error"), false);
});

test("removes the stream abort listener after normal completion", async () => {
  const settled = Promise.withResolvers();
  const controller = new AbortController();
  const signal = controller.signal;
  const removeEventListener = signal.removeEventListener.bind(signal);
  let abortListenerRemovals = 0;
  signal.removeEventListener = (type, listener, options) => {
    if (type === "abort") abortListenerRemovals += 1;
    return removeEventListener(type, listener, options);
  };
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      const stream = io.openStream(
        "inference_invoke",
        { inference_run_id: "run-1", wire_invocation_id: "wire-1", data_base64: "" },
        { expectedType: "inference_stream", signal },
      );
      for await (const _frame of stream) {
        // drain through the normal end frame
      }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("inference_invoke");
  bridge.write({
    protocol_version: 2,
    type: "inference_stream",
    lifecycle_id: lifecycleId,
    response_to: 1,
    inference_run_id: "run-1",
    wire_invocation_id: "wire-1",
    data_base64: "",
    end: true,
  });
  await settled.promise;
  const removalsAfterEnd = abortListenerRemovals;
  controller.abort();
  bridge.write(shutdownFrame());
  const { code } = await bridge.finish();
  assert.equal(code, 0);
  assert.equal(removalsAfterEnd, 1);
  assert.equal(abortListenerRemovals, 1);
});

test("rejects an already aborted inference stream before sending", async () => {
  const events = [];
  const settled = Promise.withResolvers();
  const controller = new AbortController();
  controller.abort();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      try {
        io.openStream(
          "inference_invoke",
          { inference_run_id: "run-1", wire_invocation_id: "wire-1", data_base64: "" },
          { expectedType: "inference_stream", signal: controller.signal },
        );
        events.push(["opened"]);
      } catch (error) {
        events.push([error.code, error.retry]);
      }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await settled.promise;
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(events, [["request-cancelled", "never"]]);
  assert.equal(frames.some((frame) => frame.type === "inference_invoke"), false);
});

test("main, inference, and runtime entrypoint preserve explicit cancellation", async () => {
  const events = [];
  const allowCancel = Promise.withResolvers();
  const settled = Promise.withResolvers();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      const { client, inference, run } = runtimeInferenceFor(io);
      await inference.runReady({
        run,
        context: { modelSelection: { kind: "local", id: "model-1" }, modelConfigFingerprint: fingerprint },
        request: new Uint8Array(),
        signal: new AbortController().signal,
      });
      const requests = (async function* () {
        yield inferenceClientMessage("invokeModel", "wire-explicit-cancel");
        await allowCancel.promise;
        yield inferenceClientMessage("cancelInvocation", "wire-explicit-cancel");
      })();
      const output = client.runInference(requests, { signal: new AbortController().signal });
      const message = (await output.next()).value;
      events.push([message.message.case, message.message.value.error?.code]);
      events.push(["done", (await output.next()).done]);
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  const ready = await bridge.waitFor("inference_run_request");
  bridge.write({
    protocol_version: 2,
    type: "inference_run_ready",
    lifecycle_id: lifecycleId,
    response_to: ready.correlation_id,
    inference_run_id: "run-1",
    data_base64: "",
  });
  const invoke = await bridge.waitFor("inference_invoke");
  allowCancel.resolve();
  const cancel = await bridge.waitFor("inference_cancel");
  bridge.write({
    protocol_version: 2,
    type: "inference_cancel_result",
    lifecycle_id: lifecycleId,
    response_to: cancel.correlation_id,
    inference_run_id: "run-1",
    wire_invocation_id: "wire-explicit-cancel",
    status: "cancelled",
  });
  await settled.promise;
  bridge.write({
    protocol_version: 2,
    type: "inference_stream",
    lifecycle_id: lifecycleId,
    response_to: invoke.correlation_id,
    inference_run_id: "run-1",
    wire_invocation_id: "wire-explicit-cancel",
    data_base64: "",
    end: true,
  });
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(events, [["invocationEnd", 1], ["done", true]]);
  assert.equal(frames.some((frame) => frame.type === "error"), false);
});

test("returning runtime inference early cancels and closes the real bridge stream", async () => {
  const events = [];
  const settled = Promise.withResolvers();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      const { client, inference, run } = runtimeInferenceFor(io);
      await inference.runReady({
        run,
        context: { modelSelection: { kind: "local", id: "model-1" }, modelConfigFingerprint: fingerprint },
        request: new Uint8Array(),
        signal: new AbortController().signal,
      });
      let nextCalls = 0;
      const requests = {
        [Symbol.asyncIterator]() {
          return this;
        },
        next() {
          nextCalls += 1;
          if (nextCalls === 1) {
            return Promise.resolve({
              done: false,
              value: inferenceClientMessage("invokeModel", "wire-early-runtime-return"),
            });
          }
          return new Promise(() => {});
        },
        async return() {
          events.push(["requests-return"]);
          return { done: true };
        },
      };
      const output = client.runInference(requests, { signal: new AbortController().signal });
      const message = (await output.next()).value;
      events.push([message.message.case]);
      await output.return();
      events.push(["returned"]);
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  const ready = await bridge.waitFor("inference_run_request");
  bridge.write({
    protocol_version: 2,
    type: "inference_run_ready",
    lifecycle_id: lifecycleId,
    response_to: ready.correlation_id,
    inference_run_id: "run-1",
    data_base64: "",
  });
  const invoke = await bridge.waitFor("inference_invoke");
  bridge.write({
    protocol_version: 2,
    type: "inference_stream",
    lifecycle_id: lifecycleId,
    response_to: invoke.correlation_id,
    inference_run_id: "run-1",
    wire_invocation_id: "wire-early-runtime-return",
    data_base64: "",
    end: false,
  });
  const cancel = await bridge.waitFor("inference_cancel");
  bridge.write({
    protocol_version: 2,
    type: "inference_cancel_result",
    lifecycle_id: lifecycleId,
    response_to: cancel.correlation_id,
    inference_run_id: "run-1",
    wire_invocation_id: "wire-early-runtime-return",
    status: "cancelled",
  });
  await settled.promise;
  bridge.write({
    protocol_version: 2,
    type: "inference_stream",
    lifecycle_id: lifecycleId,
    response_to: invoke.correlation_id,
    inference_run_id: "run-1",
    wire_invocation_id: "wire-early-runtime-return",
    data_base64: "",
    end: true,
  });
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(events, [["invocationResponse"], ["requests-return"], ["returned"]]);
  assert.equal(frames.some((frame) => frame.type === "error"), false);
});

test("settles inference cancel and finish errors and timeouts without hanging", async () => {
  const events = [];
  const settled = Promise.withResolvers();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      for (const [type, expectedType, fields] of [
        ["inference_cancel", "inference_cancel_result", { inference_run_id: "run-1", wire_invocation_id: "wire-1" }],
        ["inference_finish", "inference_finish_result", { inference_run_id: "run-1", data_base64: "" }],
      ]) {
        try {
          await io.request(type, fields, { expectedType });
          events.push([type, "resolved"]);
        } catch (error) {
          events.push([type, error.code, error.retry]);
        }
      }
      try {
        await io.request(
          "inference_finish",
          { inference_run_id: "run-2", data_base64: "" },
          {
            expectedType: "inference_finish_result",
            timeoutMs: 25,
            timeout: { code: "protocol-error", retry: "never" },
          },
        );
      } catch (error) {
        events.push(["inference_finish-timeout", error.code, error.retry, error.fatal]);
      }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("inference_cancel");
  bridge.write(peerError(1, { code: "invocation-not-found", message: "gone" }));
  await bridge.waitFor("inference_finish");
  bridge.write(peerError(2, { code: "protocol-error", message: "finish failed", retry: "never" }));
  await settled.promise;
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(events, [
    ["inference_cancel", "invocation-not-found", "never"],
    ["inference_finish", "protocol-error", "never"],
    ["inference_finish-timeout", "protocol-error", "never", false],
  ]);
  assert.equal(frames.some((frame) => frame.type === "error"), false);
});

test("fails the lifecycle for a forged response to an unallocated correlation", async () => {
  const gate = Promise.withResolvers();
  const started = Promise.withResolvers();
  let handlerFinished = false;
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      started.resolve();
      await gate.promise;
      handlerFinished = true;
      state.active = false;
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await started.promise;
  bridge.write({
    protocol_version: 2,
    type: "agent_tool_result",
    lifecycle_id: lifecycleId,
    response_to: 1,
    tool: "web_search",
    data_base64: Buffer.from("FORGED").toString("base64"),
    error: null,
  });
  const failure = await bridge.waitFor("error");
  assert.equal(failure.code, "unknown-response-id");
  gate.resolve();
  const { code } = await bridge.finish();
  assert.equal(code, 1);
  assert.equal(handlerFinished, true);
});

test("returns a non-zero exit for a fatal error discovered during close", async () => {
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      state.active = false;
      try {
        await io.request(
          "agent_tool_request",
          { tool: "web_search", data_base64: "" },
          { expectedType: "agent_tool_result", timeoutMs: 5000 },
        );
      } catch {
        throw protocolError("protocol-error", "late fatal", { fatal: true });
      }
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("agent_tool_request");
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 1);
  assert.ok(frames.some((frame) => frame.type === "error" && frame.code === "protocol-error"));
});

test("wakes a blocked stdin read when a handler fails fatally", { timeout: 5000 }, async () => {
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const { app } = recordingApplication({
    startTurn: async (_frame, _io, state) => {
      started.resolve();
      await release.promise;
      state.active = false;
      throw protocolError("protocol-error", "handler failed", { fatal: true });
    },
  });
  const bridge = await startBridge(app, { input: pendingInput() });
  bridge.write(hello());
  bridge.write(runRequest());
  await started.promise;
  await new Promise((resolve) => setImmediate(resolve));
  release.resolve();
  const { code, frames } = await bridge.finish();
  assert.equal(code, 1);
  assert.ok(frames.some((frame) => frame.type === "error" && frame.code === "protocol-error"));
});

test("truncates multi-byte error messages before encoding", async () => {
  const { app } = recordingApplication({
    startTurn: async (_frame, _io, state) => {
      state.active = false;
      throw protocolError("protocol-error", "中".repeat(2000), { fatal: true });
    },
  });
  const { code, frames } = await runBridge(app, [encodeFrame(hello()), encodeFrame(runRequest())]);
  assert.equal(code, 1);
  const failure = frames.find((frame) => frame.type === "error");
  assert.ok(failure);
  assert.ok(Buffer.byteLength(failure.message, "utf8") <= 4096);
  assert.ok(!failure.message.includes("\uFFFD"));
});

test("drops foreign shutdowns, foreign responses, and hello-time shutdowns", async () => {
  const started = Promise.withResolvers();
  const { app, calls } = recordingApplication({
    startTurn: async (_frame, _io, state) => {
      started.resolve();
      state.active = false;
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(shutdownFrame(otherLifecycle));
  bridge.write(runRequest());
  await started.promise;
  bridge.write(shutdownFrame());
  const first = await bridge.finish();
  assert.equal(first.code, 0);
  assert.deepEqual(first.frames.map((frame) => frame.type), ["hello_ready", "shutdown_ack"]);
  assert.ok(calls.some((call) => call[0] === "startTurn"));

  const helloTime = await runBridge(recordingApplication().app, [encodeFrame(shutdownFrame())]);
  assert.equal(helloTime.code, 1);
  assert.equal(helloTime.frames[0].code, "protocol-error");

  const events = [];
  const responded = Promise.withResolvers();
  const foreignResponse = recordingApplication({
    startTurn: async (_frame, io, state) => {
      try {
        const frame = await io.request(
          "agent_tool_request",
          { tool: "web_search", data_base64: "" },
          { expectedType: "agent_tool_result" },
        );
        events.push(["result", Buffer.from(frame.data_base64, "base64").toString()]);
      } catch (error) {
        events.push(["error", error.code]);
      }
      state.active = false;
      responded.resolve();
    },
  });
  const second = await startBridge(foreignResponse.app);
  second.write(hello());
  second.write(runRequest());
  await second.waitFor("agent_tool_request");
  second.write(peerError(1, { lifecycle_id: otherLifecycle, code: "protocol-error", message: "foreign" }));
  second.write({
    protocol_version: 2,
    type: "agent_tool_result",
    lifecycle_id: otherLifecycle,
    response_to: 1,
    tool: "web_search",
    data_base64: Buffer.from("foreign").toString("base64"),
    error: null,
  });
  second.write({
    protocol_version: 2,
    type: "agent_tool_result",
    lifecycle_id: lifecycleId,
    response_to: 1,
    tool: "web_search",
    data_base64: Buffer.from("local").toString("base64"),
    error: null,
  });
  await responded.promise;
  second.write(shutdownFrame());
  const third = await second.finish();
  assert.equal(third.code, 0);
  assert.deepEqual(events, [["result", "local"]]);
});

test("rejects new bridge requests after closing starts", async () => {
  const events = [];
  const settled = Promise.withResolvers();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      for (const label of ["first", "second"]) {
        try {
          await io.request(
            "agent_tool_request",
            { tool: "web_search", data_base64: "" },
            { expectedType: "agent_tool_result", timeoutMs: 5000 },
          );
          events.push([label, "resolved"]);
        } catch (error) {
          events.push([label, error.code]);
        }
      }
      try {
        io.openStream(
          "inference_invoke",
          { inference_run_id: "run-1", wire_invocation_id: "wire-1", data_base64: "" },
          { expectedType: "inference_stream" },
        );
        events.push(["stream", "resolved"]);
      } catch (error) {
        events.push(["stream", error.code]);
      }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("agent_tool_request");
  bridge.write(shutdownFrame());
  await settled.promise;
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(events, [
    ["first", "shutdown-in-progress"],
    ["second", "shutdown-in-progress"],
    ["stream", "shutdown-in-progress"],
  ]);
  assert.equal(frames.filter((frame) => frame.type === "agent_tool_request").length, 1);
  assert.equal(frames.some((frame) => frame.type === "inference_invoke"), false);
  assert.equal(frames.at(-1).type, "shutdown_ack");
});

test("cancels a pending web tool and drops its late response", async () => {
  const { createAgentToolsClient } = require("../agent_tools.cjs");
  const events = [];
  const settled = Promise.withResolvers();
  const controller = new AbortController();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      try {
        await createAgentToolsClient({ transport: io }).runWebSearch(
          Buffer.from([10, 1, 113]), { signal: controller.signal },
        );
        events.push(["resolved"]);
      } catch (error) {
        events.push([error.code, error.retry]);
      }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  const request = await bridge.waitFor("agent_tool_request");
  controller.abort();
  await settled.promise;
  bridge.write({
    protocol_version: 2,
    type: "agent_tool_result",
    lifecycle_id: lifecycleId,
    response_to: request.correlation_id,
    tool: "web_search",
    data_base64: Buffer.from("late").toString("base64"),
    error: null,
  });
  bridge.write(shutdownFrame());
  const { code, frames } = await bridge.finish();
  assert.equal(code, 0);
  assert.deepEqual(events, [["request-cancelled", "never"]]);
  assert.equal(frames.some((frame) => frame.type === "error"), false);
  assert.deepEqual(frames.filter((frame) => frame.type === "agent_tool_cancel").map((frame) => frame.request_correlation_id), [request.correlation_id]);
  assert.equal(frames.at(-1).type, "shutdown_ack");
});

test("real run service emits exactly one turn_end and no error on shutdown and EOF", async () => {
  for (const ending of ["shutdown", "eof"]) {
    const service = createRunService({
      serveRun: runtime.serveRun,
      createContext: runtime.createContext,
      hostedSessionRunner: {
        run: ({ ctx }) =>
          new Promise((_resolve, reject) => {
            const fail = () => reject(Object.assign(new Error("aborted"), { code: "request-cancelled" }));
            if (ctx.signal.aborted) fail();
            else ctx.signal.addEventListener("abort", fail, { once: true });
          }),
      },
      codecs: { AgentClientMessage: runtime.AgentClientMessage, AgentServerMessage: runtime.AgentServerMessage },
    });
    const app = createBridgeApplication({
      target: "darwin-arm64",
      manifestSha256: fingerprint,
      runtimeSha256: fingerprint,
      run: service,
      host: {
        checkpointBarrier: async () => {},
        finishModelSwitch: async () => {},
        closeLifecycle: async () => {},
      },
      inference: { handleHeartbeat: async () => {}, closeLifecycle: async () => {} },
      close: async () => {},
    });
    const message = new runtime.AgentClientMessage({
      message: {
        case: "runRequest",
        value: new runtime.AgentRunRequest({
          conversationState: new runtime.ConversationStateStructure(),
          action: new runtime.ConversationAction({}),
        }),
      },
    });
    const frame = runRequest({ data_base64: Buffer.from(message.toBinary()).toString("base64") });
    const bridge = await startBridge(app);
    bridge.write(hello());
    bridge.write(frame);
    await bridge.waitFor("server_message");
    if (ending === "shutdown") bridge.write(shutdownFrame());
    else bridge.end();
    const { code, frames } = await bridge.finish();
    assert.equal(code, 0);
    assert.equal(frames.filter((entry) => entry.type === "turn_end").length, 1);
    assert.equal(frames.filter((entry) => entry.type === "turn_end")[0].outcome, "cancelled");
    assert.equal(frames.some((entry) => entry.type === "error"), false);
    if (ending === "shutdown") assert.equal(frames.at(-1).type, "shutdown_ack");
  }
});

test("shutdown closes the host lifecycle once across run, host, inference, and assembly", async () => {
  const calls = [];
  const sessionsApi = {
    createHostedSession: async ({ context }) => ({
      lifecycleId: context.lifecycleId,
      sessionId: context.sessionId,
      closed: false,
    }),
    runTurn: async (input) => ({
      events: input.events,
      settled: Promise.resolve({
        status: "completed",
        requestId: input.requestId,
        turnId: input.turnId,
        usage: null,
        error: null,
      }),
    }),
    cancelTurn: async (identity) => ({
      status: "cancelled",
      requestId: identity.requestId,
      turnId: identity.turnId,
      usage: null,
      error: { code: "request-cancelled", message: "x", retry: "never" },
    }),
    closeSession: async () => calls.push("hosted.closeSession"),
    closeLifecycle: async () => calls.push("hosted.closeLifecycle"),
  };
  const turns = createTurnOwner({
    lifecycleId,
    sessions: sessionsApi,
    storage: { closeLifecycle: async () => calls.push("storage.closeLifecycle") },
  });
  const transport = createTransportApplication({
    turns,
    barrier: { checkpointBarrier: async () => { throw new Error("unused"); } },
    switches: { finishModelSwitch: async () => { throw new Error("unused"); } },
  });
  const service = createRunService({
    serveRun: runtime.serveRun,
    createContext: runtime.createContext,
    codecs: {
      AgentClientMessage: runtime.AgentClientMessage,
      AgentServerMessage: runtime.AgentServerMessage,
    },
    turns,
  });
  const app = createBridgeApplication({
    target: "darwin-arm64",
    manifestSha256: fingerprint,
    runtimeSha256: fingerprint,
    run: service,
    host: transport,
    inference: {
      handleHeartbeat: async () => {},
      closeLifecycle: async () => calls.push("inference.closeLifecycle"),
    },
    close: async () => calls.push("assembly.close"),
  });
  const { code, frames } = await runBridge(app, [encodeFrame(hello()), encodeFrame(shutdownFrame())]);
  assert.equal(code, 0);
  assert.equal(frames.at(-1).type, "shutdown_ack");
  assert.equal(frames.at(-1).status, "clean");
  assert.deepEqual(calls, [
    "hosted.closeLifecycle",
    "storage.closeLifecycle",
    "inference.closeLifecycle",
    "assembly.close",
  ]);
});

function bridgeContext(sessionId) {
  return {
    lifecycleId,
    sessionId,
    modelSelection: { kind: "local", id: "model-1", parameters: {} },
    modelConfigFingerprint: fingerprint,
    conversationIdentity: { subagentKind: null, parentConversationId: null, parentToolCallId: null },
    workspaceOverride: null,
  };
}

function bridgePrepare(sessionId) {
  return {
    sessionId,
    requestId: "request-1",
    initialHistory: new Uint8Array(),
    prefetchedBlobs: [],
    blobResolver: { getBlob: async () => ({ status: "not_found" }) },
    allowCreate: true,
    retryContext: "run",
    signal: new AbortController().signal,
  };
}

function hostHarness(failBarrier = false) {
  const calls = [];
  const sessions = [];
  const sessionsApi = {
    createHostedSession: async ({ context }) => {
      calls.push(["create", context.sessionId]);
      const session = { lifecycleId: context.lifecycleId, sessionId: context.sessionId };
      sessions.push(session);
      return session;
    },
    runTurn: async (input) => ({
      events: (async function* () {})(),
      settled: Promise.resolve({
        status: "completed",
        requestId: input.requestId,
        turnId: input.turnId,
        usage: null,
        error: null,
      }),
    }),
    cancelTurn: async (identity) => ({
      status: "cancelled",
      requestId: identity.requestId,
      turnId: identity.turnId,
      usage: null,
      error: { code: "request-cancelled", message: "x", retry: "never" },
    }),
    closeSession: async (session) => calls.push(["closeSession", session.sessionId]),
    subscribeExecEvents: async () => ({ closed: false, close: async () => {} }),
  };
  const backend = {
    prepareSession: async (input) => ({ sessionId: input.sessionId, status: "ready", error: null }),
    consumePreparedSessionStore: async (prepared) => ({ sessionId: prepared.sessionId }),
    exportLatestCheckpoint: async (sessionId) => ({ sessionId, history: new Uint8Array(), blobs: [], lastEventId: null }),
    closeSession: async (sessionId) => calls.push(["storageClose", sessionId]),
    recoverLifecycle: async () => ({ sessions: [], committed: [], rolledBack: [], failures: [] }),
  };
  const barrier = {
    checkpointBarrier: async (input) => {
      if (input.mode === "export_latest") {
        return {
          mode: "export_latest",
          snapshot: { sessionId: input.session.sessionId, history: new Uint8Array([1]), blobs: [], lastEventId: "4" },
        };
      }
      if (failBarrier) {
        return {
          mode: "reconcile_client",
          session: null,
          snapshot: null,
          error: { code: "checkpoint-invalid", message: "bad snapshot", retry: "explicit-model" },
        };
      }
      const session = await input.openSession();
      return {
        mode: "reconcile_client",
        session,
        snapshot: { sessionId: session.sessionId, history: new Uint8Array([2]), blobs: [], lastEventId: "5" },
      };
    },
  };
  const switches = {
    finishModelSwitch: async () => ({
      session: sessions.at(-1),
      checkpoint: { sessionId: sessions.at(-1).sessionId, history: new Uint8Array([3]), blobs: [], lastEventId: "6" },
      delivery: {
        request_id: "old-request",
        turn_id: "old-turn",
        event_id: "8",
        checkpoint_update_base64: Buffer.from("switch").toString("base64"),
      },
      settlement: { status: "cancelled", requestId: "old-request", turnId: "old-turn", usage: null, error: { code: "request-cancelled", message: "x", retry: "never" } },
      alreadyRecorded: false,
    }),
  };
  const turns = createTurnOwner({
    lifecycleId,
    sessions: sessionsApi,
    storage: createHostStorage({ backend }),
  });
  const service = createTransportApplication({ turns, barrier, switches });
  const app = createBridgeApplication({
    target: "darwin-arm64",
    manifestSha256: fingerprint,
    runtimeSha256: fingerprint,
    run: {
      startTurn: async () => {},
      pushClientMessage: async () => {},
      cancelRun: async () => {},
      close: async () => {},
    },
    host: service,
    inference: { handleHeartbeat: async () => {}, closeLifecycle: async () => {} },
    close: async () => {},
  });
  return { app, service, calls, sessions };
}

function reconcileBarrier(overrides = {}) {
  return {
    ...barrier(),
    mode: "reconcile_client",
    turn_id: null,
    expected_cancellation: {
      switch_id: "switch-1",
      request_id: "old-request",
      turn_id: "old-turn",
      reason: "model-switch",
    },
    data_base64: "",
    model_selection: { kind: "local", id: "model-1", parameters: {} },
    model_config_fingerprint: fingerprint,
    conversation_identity: {
      subagent_kind: null,
      parent_conversation_id: null,
      parent_tool_call_id: null,
    },
    workspace_override: null,
    allow_create: true,
    ...overrides,
  };
}

test("maps a contract-shaped export_latest barrier through main and host", async () => {
  const { app, service } = hostHarness();
  const session = await service.openSession({ prepare: bridgePrepare("session-1"), context: bridgeContext("session-1") });
  const { code, frames } = await runBridge(app, [encodeFrame(hello()), encodeFrame(barrier({ session_id: session.sessionId }))]);
  assert.equal(code, 0);
  const result = frames.find((frame) => frame.type === "checkpoint_result");
  assert.equal(result.mode, "export_latest");
  assert.equal("status" in result, false);
  assert.equal(result.session_id, "session-1");
  assert.equal(result.last_event_id, "4");
  assert.equal(result.data_base64, Buffer.from([1]).toString("base64"));
  assert.equal(result.error, null);
});

test("maps a contract-shaped reconcile_client barrier and returns the opened session", async () => {
  const { app, service, sessions } = hostHarness();
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(reconcileBarrier());
  const result = await bridge.waitFor("checkpoint_result");
  assert.equal(result.mode, "reconcile_client");
  assert.equal("status" in result, false);
  assert.equal(result.session_id, "session-1");
  assert.equal(result.last_event_id, "5");
  assert.equal(result.data_base64, Buffer.from([2]).toString("base64"));
  assert.equal(sessions.length, 1);
  const turn = await service.runTurn({
    session: sessions[0],
    context: bridgeContext("session-1"),
    requestId: "request-2",
    turnId: "turn-2",
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: new AbortController().signal,
  });
  await turn.settled;
  bridge.write(shutdownFrame());
  const { code } = await bridge.finish();
  assert.equal(code, 0);
});

test("maps a reconcile_client error result without a session", async () => {
  const { app, sessions } = hostHarness(true);
  const { code, frames } = await runBridge(app, [encodeFrame(hello()), encodeFrame(reconcileBarrier())]);
  assert.equal(code, 0);
  const result = frames.find((frame) => frame.type === "checkpoint_result");
  assert.equal("status" in result, false);
  assert.equal(result.session_id, null);
  assert.equal(result.error.code, "checkpoint-invalid");
  assert.equal(result.error.retry, "explicit-model");
  assert.equal(sessions.length, 0);
});
test("stream end drains every admitted response even when the consumer is behind capacity", async () => {
  const release = Promise.withResolvers();
  const settled = Promise.withResolvers();
  const received = [];
  let failure;
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      const stream = io.openStream("inference_invoke", {
        inference_run_id: "burst-run", wire_invocation_id: "burst-call", data_base64: "",
      }, { expectedType: "inference_stream" });
      await release.promise;
      try {
        for await (const frame of stream) received.push(Number(Buffer.from(frame.data_base64, "base64").toString()));
      } catch (error) { failure = error.code; }
      state.active = false;
      settled.resolve();
    },
  });
  const bridge = await startBridge(app);
  bridge.write(hello());
  bridge.write(runRequest());
  await bridge.waitFor("inference_invoke");
  for (let index = 0; index < 130; index++) bridge.write({
    protocol_version: 2, type: "inference_stream", lifecycle_id: lifecycleId,
    response_to: 1, inference_run_id: "burst-run", wire_invocation_id: "burst-call",
    data_base64: Buffer.from(String(index)).toString("base64"), end: index === 129,
  });
  await new Promise(resolve => setImmediate(resolve));
  release.resolve();
  await settled.promise;
  bridge.write(shutdownFrame());
  const { code } = await bridge.finish();
  assert.equal(failure, undefined);
  assert.equal(code, 0);
  assert.deepEqual(received, Array.from({ length: 130 }, (_, index) => index));
});

test("Web tool deadlines belong to Rust even after the bridge request timeout", async () => {
  const { createAgentToolsClient } = require("../agent_tools.cjs");
  const completed = Promise.withResolvers();
  const { app } = recordingApplication({
    startTurn: async (_frame, io, state) => {
      try {
        const client = createAgentToolsClient({ transport: io });
        await assert.rejects(client.runWebSearch(Buffer.from([10, 1, 113])), error => {
          assert.ok(error instanceof runtime.ConnectError);
          assert.equal(error.code, runtime.Code.DeadlineExceeded);
          assert.equal(error.rawMessage, "agent tool request exceeded its deadline");
          return true;
        });
        completed.resolve();
      } catch (error) { completed.reject(error); }
      finally { state.active = false; }
    },
  });
  const bridge = await startBridge(app, { requestTimeoutMs: 10 });
  try {
    bridge.write(hello());
    bridge.write(runRequest());
    const request = await bridge.waitFor("agent_tool_request");
    await new Promise(resolve => setTimeout(resolve, 40));
    bridge.write({
      protocol_version: 2, lifecycle_id: lifecycleId, type: "agent_tool_result",
      response_to: request.correlation_id, tool: "web_search", data_base64: null,
      error: { code: "deadline_exceeded", retry: "new-request", message: "agent tool request exceeded its deadline" },
    });
    await completed.promise;
  } finally {
    bridge.write(shutdownFrame());
    const result = await bridge.finish();
    assert.equal(result.code, 0);
    assert.equal(result.frames.some(frame => frame.type === "agent_tool_cancel"), false);
  }
});

test("a pending model switch must not block its client's KV acknowledgement", async () => {
  const started = Promise.withResolvers();
  const acknowledged = Promise.withResolvers();
  const completed = Promise.withResolvers();
  const events = [];
  const { app } = recordingApplication({
    async finishModelSwitch() {
      events.push("switch-started");
      started.resolve();
      await acknowledged.promise;
      events.push("switch-completed");
      completed.resolve();
    },
    async pushClientMessage() {
      events.push("kv-acknowledged");
      acknowledged.resolve();
    },
  });
  const bridge = await startBridge(app);
  let timer;
  try {
    bridge.write(hello());
    await bridge.waitFor("hello_ready");
    bridge.write({ protocol_version: 2, type: "finish_model_switch", lifecycle_id: lifecycleId,
      correlation_id: 1, switch_id: "s", switch_revision: 1, request_id: "r", turn_id: "t",
      reason: { code: "model-switch", message: "switch" } });
    await started.promise;
    const ack = new runtime.AgentClientMessage({ message: { case: "kvClientMessage", value: {
      id: 7, message: { case: "setBlobResult", value: {} },
    } } });
    bridge.write({ protocol_version: 2, type: "client_message", lifecycle_id: lifecycleId,
      request_id: "r", session_id: "session-1", turn_id: "t", data_base64: Buffer.from(ack.toBinary()).toString("base64") });
    await Promise.race([completed.promise, new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error("switch blocked its native KV acknowledgement")), 500);
    })]);
    assert.deepEqual(events, ["switch-started", "kv-acknowledged", "switch-completed"]);
  } finally {
    clearTimeout(timer);
    acknowledged.resolve();
    bridge.end();
    await bridge.finish();
  }
});
