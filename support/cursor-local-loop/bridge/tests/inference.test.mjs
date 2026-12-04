// Inference bridge: concurrent invocations, per-invocation cancel,
// finish idempotence/retry, and late-frame suppression.
import test from "node:test";
import assert from "node:assert/strict";

import inference from "../inference.cjs";
import agentTools from "../agent_tools.cjs";
import protocol from "../protocol.cjs";
import { createRequire } from "node:module";

const runtime = createRequire(import.meta.url)("../../generated/runtime.cjs");

const { createInferenceBridge } = inference;
const { createAgentToolsClient } = agentTools;

const runIdentity = {
  lifecycleId: "lifecycle-1",
  inferenceRunId: "run-1",
  sessionId: "session-1",
  requestId: "request-1",
};

const context = {
  modelSelection: { kind: "local", id: "model", parameters: {} },
  modelConfigFingerprint: "a".repeat(64),
};

function codeOf(error) {
  return error?.code;
}

function readyBytes(text = "ready") {
  return { data_base64: Buffer.from(text).toString("base64") };
}

function frame(text, end = false) {
  return { data_base64: Buffer.from(text).toString("base64"), end };
}

function bridgeFor(transport) {
  return createInferenceBridge({ transport });
}

test("evicting a finished run also evicts its individually cancelled wires", async () => {
  const bridge = bridgeFor({
    request: async (type) => {
      if (type === "inference_run_request") return readyBytes();
      if (type === "inference_cancel") return { status: "cancelled" };
      if (type === "inference_finish") return { status: "finished", cancelled_invocation_ids: [] };
      throw new Error(type);
    },
    stream: async function* () { yield frame("first"); },
  });
  const ready = (run) => bridge.runReady({ run, context, request: new Uint8Array() });
  await ready(runIdentity);
  const target = { run: runIdentity, wireInvocationId: "wire-evicted" };
  const stream = bridge.invoke({ ...target, request: new Uint8Array() });
  assert.equal((await stream.next()).done, false);
  assert.equal((await bridge.cancelInvocation(target)).status, "cancelled");
  await stream.return();
  await bridge.finishRun(runIdentity);
  assert.equal((await bridge.cancelInvocation(target)).status, "already_cancelled");
  for (let i = 0; i < 256; i++) {
    const run = { ...runIdentity, inferenceRunId: "later-" + i };
    await ready(run);
    await bridge.finishRun(run);
  }
  await assert.rejects(bridge.cancelInvocation(target), (error) => codeOf(error) === "invocation-not-found");
});

test("invoke removes its abort listener after a normal stream end", async () => {
  const controller = new AbortController();
  const addEventListener = controller.signal.addEventListener.bind(controller.signal);
  const removeEventListener = controller.signal.removeEventListener.bind(controller.signal);
  let abortListeners = 0;
  controller.signal.addEventListener = (type, listener, options) => {
    if (type === "abort") abortListeners += 1;
    addEventListener(type, listener, options);
  };
  controller.signal.removeEventListener = (type, listener, options) => {
    if (type === "abort") abortListeners -= 1;
    removeEventListener(type, listener, options);
  };
  const bridge = bridgeFor({
    request: async (type) => {
      if (type === "inference_run_request") return readyBytes();
      throw new Error(type);
    },
    stream: async function* () {
      yield frame("only");
    },
  });
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array() });
  const stream = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-listener",
    request: new Uint8Array(),
    signal: controller.signal,
  });
  assert.equal((await stream.next()).value.toString(), "only");
  assert.equal((await stream.next()).done, true);
  assert.equal(abortListeners, 0);
});

test("returning an invocation early closes the underlying stream", async () => {
  let closeCalls = 0;
  let iteratorReturns = 0;
  const bridge = bridgeFor({
    request: async (type) => {
      if (type === "inference_run_request") return readyBytes();
      throw new Error(type);
    },
    stream: () => ({
      async *[Symbol.asyncIterator]() {
        try {
          yield frame("first");
          await new Promise(() => {});
        } finally {
          iteratorReturns += 1;
        }
      },
      close: () => {
        closeCalls += 1;
      },
    }),
  });
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array() });
  const stream = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-early-return",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  assert.equal((await stream.next()).value.toString(), "first");
  assert.equal((await stream.return()).done, true);
  assert.equal(iteratorReturns, 1);
  assert.equal(closeCalls, 1);
});

test("two concurrent invocations keep their own chunks and ids", async () => {
  const gates = new Map();
  const transport = {
    request: async (type) => {
      if (type === "inference_run_request") return readyBytes();
      if (type === "inference_finish") return { status: "finished", cancelled_invocation_ids: ["wire-a", "wire-b"] };
      throw new Error(type);
    },
    stream: async function* (type, fields) {
      assert.equal(type, "inference_invoke");
      const gate = Promise.withResolvers();
      gates.set(fields.wire_invocation_id, gate);
      yield frame(`start-${fields.wire_invocation_id}`);
      await gate.promise;
      yield frame(`end-${fields.wire_invocation_id}`);
    },
  };
  const bridge = bridgeFor(transport);
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array(), signal: new AbortController().signal });
  const first = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-a",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  const second = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-b",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  assert.equal((await first.next()).value.toString(), "start-wire-a");
  assert.equal((await second.next()).value.toString(), "start-wire-b");
  gates.get("wire-a").resolve();
  gates.get("wire-b").resolve();
  assert.equal((await first.next()).value.toString(), "end-wire-a");
  assert.equal((await second.next()).value.toString(), "end-wire-b");
  assert.equal((await first.next()).done, true);
  assert.equal((await second.next()).done, true);
  await bridge.finishRun(runIdentity);
});

test("cancel targets one invocation and suppresses late frames", async () => {
  const releases = new Map();
  let cancelCalls = 0;
  const transport = {
    request: async (type, fields) => {
      if (type === "inference_run_request") return readyBytes();
      if (type === "inference_cancel") {
        cancelCalls += 1;
        return { status: cancelCalls === 1 ? "cancelled" : "already_cancelled" };
      }
      if (type === "inference_finish") return { status: "finished", cancelled_invocation_ids: ["wire-c", "wire-d"] };
      throw new Error(`${type} ${fields?.wire_invocation_id}`);
    },
    stream: async function* (type, fields) {
      const release = Promise.withResolvers();
      releases.set(fields.wire_invocation_id, release);
      yield frame(`first-${fields.wire_invocation_id}`);
      await release.promise;
      // A provider that ignores the abort must still not leak a frame after
      // the client cancelled this invocation.
      yield frame(`late-${fields.wire_invocation_id}`);
    },
  };
  const bridge = bridgeFor(transport);
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array(), signal: new AbortController().signal });
  const cancelled = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-c",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  const active = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-d",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  assert.equal((await cancelled.next()).value.toString(), "first-wire-c");
  assert.equal((await active.next()).value.toString(), "first-wire-d");
  const pending = cancelled.next();
  pending.catch(() => {});
  assert.deepEqual(await bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-c" }), {
    wireInvocationId: "wire-c",
    status: "cancelled",
  });
  assert.deepEqual(await bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-c" }), {
    wireInvocationId: "wire-c",
    status: "already_cancelled",
  });
  releases.get("wire-c").resolve();
  assert.equal((await pending).done, true);
  releases.get("wire-d").resolve();
  assert.equal((await active.next()).value.toString(), "late-wire-d");
  assert.equal((await active.next()).done, true);
  await bridge.finishRun(runIdentity);
});

test("finish waits for all active invocations and rejects later invokes", async () => {
  let finishCalls = 0;
  const transport = {
    request: async (type) => {
      if (type === "inference_run_request") return readyBytes();
      if (type === "inference_finish") {
        finishCalls += 1;
        return { status: "finished", cancelled_invocation_ids: ["wire-a", "wire-b"] };
      }
      throw new Error(type);
    },
    stream: async function* (_type, fields) {
      yield frame(`chunk-${fields.wire_invocation_id}`);
      await new Promise(() => {});
    },
  };
  const bridge = bridgeFor(transport);
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array(), signal: new AbortController().signal });
  const first = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-a",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  const second = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-b",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  await first.next();
  await second.next();
  const result = await bridge.finishRun(runIdentity);
  assert.deepEqual(result, {
    inferenceRunId: "run-1",
    status: "finished",
    cancelledInvocationIds: ["wire-a", "wire-b"],
  });
  assert.equal(finishCalls, 1);
  assert.deepEqual(await bridge.finishRun(runIdentity), result);
  assert.equal(finishCalls, 1);
  await assert.rejects(
    bridge.invoke({
      run: runIdentity,
      wireInvocationId: "wire-c",
      request: new Uint8Array(),
      signal: new AbortController().signal,
    }).next(),
    (error) => codeOf(error) === "invocation-finished",
  );
});

test("a failed finish ack is cached and not retried", async () => {
  for (const failure of ["sync", "async"]) {
    let finishAttempts = 0;
    const transport = {
      request: (type) => {
        if (type === "inference_run_request") return Promise.resolve(readyBytes());
        if (type === "inference_cancel") {
          return Promise.reject(Object.assign(new Error("no provider invocation"), { code: "invocation-not-found" }));
        }
        if (type === "inference_finish") {
          finishAttempts += 1;
          const error = Object.assign(new Error("ack timed out"), { code: "protocol-error" });
          if (failure === "sync") throw error;
          return Promise.reject(error);
        }
        throw new Error(type);
      },
      stream: async function* () {
        yield frame("chunk");
        await new Promise(() => {});
      },
    };
    const bridge = bridgeFor(transport);
    await bridge.runReady({ run: runIdentity, context, request: new Uint8Array(), signal: new AbortController().signal });
    const stream = bridge.invoke({
      run: runIdentity,
      wireInvocationId: "wire-a",
      request: new Uint8Array(),
      signal: new AbortController().signal,
    });
    await stream.next();
    await assert.rejects(bridge.finishRun(runIdentity), /ack timed out/);
    await assert.rejects(bridge.finishRun(runIdentity), /ack timed out/);
    assert.equal(finishAttempts, 1);
    await assert.rejects(
      bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-a" }),
      (error) => codeOf(error) === "invocation-not-found",
    );
    await assert.rejects(
      bridge.invoke({
        run: runIdentity,
        wireInvocationId: "wire-finished",
        request: new Uint8Array(),
        signal: new AbortController().signal,
      }).next(),
      (error) => codeOf(error) === "invocation-finished",
    );
    stream.next().catch(() => {});
  }
});

test("finish forwards the official aborted and turn-completed payload", async () => {
  let finishFields;
  const bridge = bridgeFor({
    request: async (type, fields) => {
      if (type === "inference_run_request") return readyBytes();
      if (type === "inference_finish") {
        finishFields = fields;
        return { status: "aborted", cancelled_invocation_ids: [] };
      }
      throw new Error(type);
    },
    stream: async function* () {},
  });
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array() });
  const finish = new runtime.RunInferenceFinishRun({
    aborted: true,
    turnCompleted: false,
    toolCallBatches: [{ invocationId: "wire-1", toolCalls: [{
      toolCallId: "read-1", toolIdentifier: "READ", startedAtMs: 10n,
      endedAtMs: 20n, success: false, errorClass: "NotFound",
    }] }],
  });
  const result = await bridge.finishRun(runIdentity, finish);
  assert.equal(result.status, "aborted");
  const encoded = protocol.encodeFrame({
    protocol_version: 1, type: "inference_finish", lifecycle_id: "lifecycle-1",
    correlation_id: 1, ...finishFields,
  }, { direction: "N2R" });
  const decoded = protocol.decodeFrame(encoded.subarray(4), { direction: "N2R" });
  const restored = runtime.RunInferenceFinishRun.fromBinary(Buffer.from(decoded.data_base64, "base64"));
  assert.deepEqual(restored.toJson(), finish.toJson());
});

test("finished inference runs remain idempotent without remaining active", async () => {
  let finishCalls = 0;
  const bridge = bridgeFor({
    request: async (type) => {
      if (type === "inference_run_request") return readyBytes();
      if (type === "inference_finish") {
        finishCalls += 1;
        return { status: "finished", cancelled_invocation_ids: [] };
      }
      throw new Error(type);
    },
    stream: async function* () {},
  });
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array() });
  assert.equal((await bridge.finishRun(runIdentity)).status, "finished");
  assert.equal((await bridge.finishRun(runIdentity)).status, "finished");
  assert.equal(finishCalls, 1);
  await assert.rejects(
    bridge.runReady({ run: runIdentity, context, request: new Uint8Array() }),
    /already ready/,
  );
});

test("duplicate run-ready and a second config fingerprint keep the first run", async () => {
  let readyRequests = 0;
  const transport = {
    request: async (type) => {
      if (type === "inference_run_request") {
        readyRequests += 1;
        return readyBytes(`ready-${readyRequests}`);
      }
      if (type === "inference_finish") return { status: "finished", cancelled_invocation_ids: [] };
      throw new Error(type);
    },
    stream: async function* () {},
  };
  const bridge = bridgeFor(transport);
  const first = await bridge.runReady({
    run: runIdentity,
    context,
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  assert.equal(first.toString(), "ready-1");
  await assert.rejects(
    bridge.runReady({
      run: runIdentity,
      context: { ...context, modelConfigFingerprint: "b".repeat(64) },
      request: new Uint8Array(),
      signal: new AbortController().signal,
    }),
    (error) => codeOf(error) === "protocol-error",
  );
  assert.equal(readyRequests, 1);
  await bridge.finishRun(runIdentity);
});

test("closeLifecycle aborts active streams and clears run identity", async () => {
  const transport = {
    request: async (type) => {
      if (type === "inference_run_request") return readyBytes();
      if (type === "inference_finish") return { status: "finished", cancelled_invocation_ids: [] };
      throw new Error(type);
    },
    stream: async function* (_type, _fields, signal) {
      yield frame("first");
      await new Promise((_resolve, reject) => {
        const fail = () => reject(Object.assign(new Error("closed"), { code: "request-cancelled" }));
        if (signal.aborted) fail();
        else signal.addEventListener("abort", fail, { once: true });
      });
    },
  };
  const bridge = bridgeFor(transport);
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array(), signal: new AbortController().signal });
  const stream = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-close",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  assert.equal((await stream.next()).value.toString(), "first");
  const pending = stream.next();
  pending.catch(() => {});
  await bridge.closeLifecycle();
  await assert.rejects(pending, (error) => codeOf(error) === "request-cancelled");
  await assert.rejects(
    bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-close" }),
    (error) => codeOf(error) === "invocation-not-found",
  );
  await assert.rejects(
    bridge.invoke({
      run: runIdentity,
      wireInvocationId: "wire-after",
      request: new Uint8Array(),
      signal: new AbortController().signal,
    }).next(),
    (error) => codeOf(error) === "invocation-not-found",
  );
});

test("closeLifecycle clears cancel state for the next lifecycle", async () => {
  let cancelCalls = 0;
  const transport = {
    request: async (type) => {
      if (type === "inference_run_request") return readyBytes();
      if (type === "inference_cancel") {
        cancelCalls += 1;
        return { status: "cancelled" };
      }
      if (type === "inference_finish") return { status: "finished", cancelled_invocation_ids: [] };
      throw new Error(type);
    },
    stream: async function* () {
      yield frame("first");
      await new Promise(() => {});
    },
  };
  const bridge = bridgeFor(transport);
  await bridge.runReady({
    run: runIdentity,
    context,
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  const first = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-lifecycle",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  await first.next();
  assert.deepEqual(
    await bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-lifecycle" }),
    { wireInvocationId: "wire-lifecycle", status: "cancelled" },
  );
  assert.equal(cancelCalls, 1);
  first.next().catch(() => {});
  await bridge.closeLifecycle();

  await bridge.runReady({
    run: runIdentity,
    context,
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  const second = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-lifecycle",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  await second.next();
  assert.deepEqual(
    await bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-lifecycle" }),
    { wireInvocationId: "wire-lifecycle", status: "cancelled" },
    "a new lifecycle must send the cancel ack, not reuse the old cancelled set",
  );
  assert.equal(cancelCalls, 2);
  second.next().catch(() => {});
  await bridge.closeLifecycle();
});

test("fixed GenerateImage and XSearch never send an inference frame", async () => {
  const calls = [];
  const client = createAgentToolsClient({
    transport: {
      request: async (...args) => {
        calls.push(args);
        throw new Error("fixed tools must not reach the transport");
      },
    },
  });
  await assert.rejects(
    client.runGenerateImage(),
    (error) => codeOf(error) === "unsupported-tool",
  );
  await assert.rejects(
    client.runXSearch(),
    (error) => codeOf(error) === "unsupported-tool",
  );
  assert.equal(calls.length, 0);
});
