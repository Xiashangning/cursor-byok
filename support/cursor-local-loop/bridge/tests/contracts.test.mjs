import assert from "node:assert/strict";
import test from "node:test";
import { createRequire } from "node:module";
import host from "../transport.cjs";
import storage from "../storage.cjs";
import inference from "../inference.cjs";
import agentTools from "../agent_tools.cjs";
import run from "../run.cjs";
import turn from "../turn.cjs";
import protocol from "../protocol.cjs";

const { createTransportApplication } = host;
const { createHostStorage } = storage;
const { createInferenceBridge } = inference;
const { createAgentToolsClient } = agentTools;
const { createRunService } = run;
const { createTurnOwner } = turn;
const { protocolError } = protocol;

const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");

const lifecycleId = "44444444-4444-4444-8444-444444444444";
const context = {
  lifecycleId,
  sessionId: "session-1",
  modelSelection: { kind: "local", id: "model-1", parameters: {} },
  modelConfigFingerprint: "d".repeat(64),
  conversationIdentity: { subagentKind: null, parentConversationId: null, parentToolCallId: null },
  workspaceOverride: null,
};
const runIdentity = {
  lifecycleId,
  inferenceRunId: "run-1",
  sessionId: "session-1",
  requestId: "request-1",
};

function codeOf(error) {
  return error?.code;
}

function storageBackend(overrides = {}) {
  const calls = [];
  const backend = {
    prepareSession: async (input) => {
      calls.push(["prepare", input.sessionId]);
      return { sessionId: input.sessionId, status: "ready", error: null };
    },
    consumePreparedSessionStore: async (prepared) => {
      calls.push(["consume", prepared.sessionId]);
      return { sessionId: prepared.sessionId };
    },
    exportLatestCheckpoint: async (sessionId) => ({
      sessionId,
      history: new Uint8Array(),
      blobs: [],
      lastEventId: null,
    }),
    closeSession: async (sessionId) => calls.push(["close", sessionId]),
    recoverLifecycle: async () => ({ sessions: [], committed: [], rolledBack: [], failures: [] }),
    ...overrides,
  };
  return { backend, calls };
}

function prepareInput(overrides = {}) {
  return {
    sessionId: "session-1",
    requestId: "request-1",
    initialHistory: new Uint8Array(),
    prefetchedBlobs: [],
    blobResolver: { getBlob: async () => ({ status: "not_found" }) },
    allowCreate: true,
    retryContext: "run",
    signal: new AbortController().signal,
    ...overrides,
  };
}

function exportBarrier(overrides = {}) {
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

function reconcileBarrier(overrides = {}) {
  return exportBarrier({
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
    model_config_fingerprint: "d".repeat(64),
    conversation_identity: { subagent_kind: null, parent_conversation_id: null, parent_tool_call_id: null },
    workspace_override: null,
    allow_create: true,
    ...overrides,
  });
}

test("storage returns checkpoint-invalid with context-specific retry for bad inputs", async () => {
  const { backend, calls } = storageBackend();
  const service = createHostStorage({ backend });
  const badHistory = await service.prepareSession(prepareInput({ initialHistory: "not-bytes" }));
  assert.equal(badHistory.status, "error");
  assert.equal(badHistory.error.code, "checkpoint-invalid");
  assert.equal(badHistory.error.retry, "new-request");
  const switchHistory = await service.prepareSession(
    prepareInput({ initialHistory: "not-bytes", retryContext: "switch" }),
  );
  assert.equal(switchHistory.error.retry, "explicit-model");
  const badHash = await service.prepareSession(
    prepareInput({ prefetchedBlobs: [{ hash: "bad", bytes: new Uint8Array() }] }),
  );
  assert.equal(badHash.status, "error");
  assert.equal(badHash.error.code, "checkpoint-invalid");
  const badBytes = await service.prepareSession(
    prepareInput({ prefetchedBlobs: [{ hash: "a".repeat(64), bytes: "not-bytes" }] }),
  );
  assert.equal(badBytes.status, "error");
  assert.equal(calls.length, 0);
});

test("storage consumes a preparation exactly once and rejects error preparations", async () => {
  const { backend, calls } = storageBackend();
  const service = createHostStorage({ backend });
  const prepared = await service.prepareSession(prepareInput());
  assert.equal(prepared.status, "ready");
  assert.equal((await service.consumePreparedSessionStore(prepared)).sessionId, "session-1");
  await assert.rejects(service.consumePreparedSessionStore(prepared), (error) => codeOf(error) === "stale-request");

  const failed = storageBackend({
    prepareSession: async (input) => ({
      sessionId: input.sessionId,
      status: "error",
      error: { code: "checkpoint-blob-missing", message: "missing", retry: "never" },
    }),
  });
  const failedService = createHostStorage({ backend: failed.backend });
  const errorPrepared = await failedService.prepareSession(prepareInput());
  assert.equal(errorPrepared.error.retry, "new-request");
  await assert.rejects(failedService.consumePreparedSessionStore(errorPrepared), (error) => codeOf(error) === "stale-request");
  assert.equal(failed.calls.filter((call) => call[0] === "consume").length, 0);
});

test("storage rejects a cancellation that arrives after backend preparation", async () => {
  const controller = new AbortController();
  const { backend } = storageBackend({
    prepareSession: async (input) => {
      controller.abort();
      return { sessionId: input.sessionId, status: "ready", error: null };
    },
  });
  const service = createHostStorage({ backend });
  const prepared = await service.prepareSession(prepareInput({ signal: controller.signal }));
  assert.equal(prepared.status, "error");
  assert.equal(prepared.error.code, "request-cancelled");
  await assert.rejects(service.consumePreparedSessionStore(prepared), (error) => codeOf(error) === "stale-request");
});

test("storage rejects unresolved recovery and invalid snapshots", async () => {
  const { backend } = storageBackend({
    recoverLifecycle: async () => ({ sessions: ["s"], committed: [], rolledBack: [], failures: [{ path: "x" }] }),
    exportLatestCheckpoint: async () => ({ sessionId: "other", history: new Uint8Array() }),
  });
  const service = createHostStorage({ backend });
  await assert.rejects(service.recoverLifecycle(), (error) => codeOf(error) === "storage-recovery-failed");
  await assert.rejects(service.exportLatestCheckpoint("session-1"), /invalid checkpoint snapshot/);
});

function hostFixture(failReconcile = false) {
  const calls = [];
  const sessions = [];
  const sessionsApi = {
    createHostedSession: async ({ context: turnContext, store }) => {
      calls.push(["create", turnContext.sessionId, store.sessionId]);
      const session = { lifecycleId: turnContext.lifecycleId, sessionId: turnContext.sessionId };
      sessions.push(session);
      return session;
    },
    runTurn: async (input) => {
      calls.push(["run", input.turnId]);
      return { events: (async function* () {})(), settled: Promise.resolve({ status: "completed" }) };
    },
    cancelTurn: async (identity) => {
      calls.push(["cancel", identity.turnId]);
      return {
        status: "cancelled",
        requestId: identity.requestId,
        turnId: identity.turnId,
        usage: null,
        error: { code: "request-cancelled", message: "x", retry: "never" },
      };
    },
    closeSession: async (session) => calls.push(["closeSession", session.sessionId]),
    subscribeExecEvents: async () => ({ closed: false, close: async () => {} }),
  };
  const barrier = {
    checkpointBarrier: async (input) => {
      if (input.mode === "export_latest") {
        return {
          mode: "export_latest",
          snapshot: { sessionId: input.session.sessionId, history: new Uint8Array([1]), blobs: [], lastEventId: null },
        };
      }
      if (failReconcile) {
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
      checkpoint: { history: new Uint8Array([2]), lastEventId: "9" },
      delivery: {
        request_id: "old-request",
        turn_id: "old-turn",
        event_id: "8",
        checkpoint_update_base64: Buffer.from("switch").toString("base64"),
      },
    }),
  };
  return { calls, sessions, sessionsApi, barrier, switches };
}

function hostApplication(fixture, storageService = createHostStorage({ backend: storageBackend().backend })) {
  const turns = createTurnOwner({ lifecycleId, sessions: fixture.sessionsApi, storage: storageService });
  return createTransportApplication({ turns, barrier: fixture.barrier, switches: fixture.switches });
}

test("host opens prepare/consume/create once and rejects a duplicate live session", async () => {
  const fixture = hostFixture();
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });
  assert.equal(opened.sessionId, "session-1");
  assert.deepEqual(storageCalls, [["prepare", "session-1"], ["consume", "session-1"]]);
  await assert.rejects(
    service.openSession({ prepare: prepareInput(), context }),
    /already has a live hosted session/,
  );
});

test("host closes, reopens, and runs the same session id without stale state", async () => {
  const fixture = hostFixture();
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const first = await service.openSession({ prepare: prepareInput(), context });
  await service.closeSession(first);
  const second = await service.openSession({ prepare: prepareInput(), context });
  assert.notEqual(first, second);
  const turn = await service.runTurn({
    session: second,
    context,
    requestId: "request-2",
    turnId: "turn-2",
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: new AbortController().signal,
  });
  assert.ok(turn.settled);
  assert.deepEqual(storageCalls.filter((call) => call[0] === "close"), [["close", "session-1"]]);
});

test("host opens a session when consume commits before cancellation", async () => {
  const fixture = hostFixture();
  const controller = new AbortController();
  const { backend, calls: storageCalls } = storageBackend({
    consumePreparedSessionStore: async (prepared) => {
      controller.abort();
      storageCalls.push(["consume", prepared.sessionId]);
      return { sessionId: prepared.sessionId };
    },
  });
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput({ signal: controller.signal }), context });
  assert.equal(opened.sessionId, "session-1");
  assert.ok(fixture.calls.some((call) => call[0] === "create"));
  assert.ok(storageCalls.some((call) => call[0] === "consume"));
});

function clientMessageFrame(turnId, sessionId = "session-1") {
  const message = new runtime.AgentClientMessage({
    message: {
      case: "kvClientMessage",
      value: new runtime.KvClientMessage({
        id: 1,
        message: { case: "setBlobResult", value: { error: null } },
      }),
    },
  });
  return {
    request_id: "request-1",
    session_id: sessionId,
    turn_id: turnId,
    data_base64: Buffer.from(message.toBinary()).toString("base64"),
  };
}

test("run service bounds its serveRun request queue", async () => {
  const service = runService({
    maxQueueItems: 1,
    queueTimeoutMs: 20,
    hostedSessionRunner: { run: async () => {} },
    serveRun: async function* (_services, requests, context) {
      for await (const _message of requests) {
        await new Promise((_resolve, reject) => {
          const fail = () => reject(Object.assign(new Error("aborted"), { code: "request-cancelled" }));
          if (context.signal.aborted) fail();
          else context.signal.addEventListener("abort", fail, { once: true });
        });
      }
    },
  });
  const io = { send: async () => {}, sendError: async () => {} };
  const handle = await service.startTurn(runFrame("turn-queue"), io);
  await service.pushClientMessage(
    clientMessageFrame("turn-queue"),
    io,
  );
  await assert.rejects(
    service.pushClientMessage(
      clientMessageFrame("turn-queue"),
      io,
    ),
    (error) => codeOf(error) === "ipc-backpressure-timeout",
  );
  handle.settled.catch(() => {});
  await service.close();
});

test("host closeSession cancels an active turn before closing storage", async () => {
  const fixture = hostFixture();
  const settled = Promise.withResolvers();
  fixture.sessionsApi.runTurn = async (input) => {
    fixture.calls.push(["run", input.turnId]);
    return { events: (async function* () {})(), settled: settled.promise };
  };
  fixture.sessionsApi.cancelTurn = async (identity) => {
    fixture.calls.push(["cancel", identity.turnId]);
    settled.resolve({ status: "cancelled", requestId: identity.requestId, turnId: identity.turnId, usage: null, error: { code: "request-cancelled", message: "x", retry: "never" } });
    return settled.promise;
  };
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });
  await service.runTurn({
    session: opened,
    context,
    requestId: "request-1",
    turnId: "turn-1",
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: new AbortController().signal,
  });
  await service.closeSession(opened);
  assert.ok(fixture.calls.some((call) => call[0] === "cancel" && call[1] === "turn-1"));
  assert.ok(storageCalls.some((call) => call[0] === "close" && call[1] === "session-1"));
});

test("host runs turns serially per session and rejects model-switch cancel", async () => {
  const fixture = hostFixture();
  const service = hostApplication(fixture);
  const opened = await service.openSession({ prepare: prepareInput(), context });
  const turn = await service.runTurn({
    session: opened,
    context,
    requestId: "request-1",
    turnId: "turn-1",
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: new AbortController().signal,
  });
  assert.ok(turn.settled);
  await assert.rejects(
    service.cancelTurn({ lifecycleId, sessionId: "session-1", requestId: "r", turnId: "t" }, { code: "model-switch", message: "x" }),
    /finishModelSwitch/,
  );
});

test("host bridges checkpoint and switch frames", async () => {
  const fixture = hostFixture();
  const service = hostApplication(fixture);
  const opened = await service.openSession({ prepare: prepareInput(), context });
  const sent = [];
  const io = { send: async (type, fields) => sent.push([type, fields]) };
  await service.checkpointBarrier(
    {
      session_id: opened.sessionId,
      request_id: "r",
      turn_id: "t",
      switch_id: "sw",
      switch_revision: 1,
      mode: "export_latest",
      correlation_id: 3,
    },
    io,
  );
  assert.equal(sent.at(-1)[0], "checkpoint_result");
  assert.equal(sent.at(-1)[1].status, undefined);
  assert.equal(sent.at(-1)[1].session_id, "session-1");
  assert.equal(sent.at(-1)[1].data_base64, Buffer.from([1]).toString("base64"));
  await service.finishModelSwitch({ switch_id: "sw", request_id: "r", turn_id: "t", correlation_id: 4, reason: { code: "model-switch", message: "switch" } }, io);
  assert.equal(sent.at(-1)[0], "switch_model_result");
  assert.equal(sent.at(-1)[1].delivery.event_id, "8");
});

test("host returns a reconcile checkpoint or its error", async () => {
  const successful = hostFixture();
  const successService = hostApplication(successful);
  const successFrames = [];
  await successService.checkpointBarrier(reconcileBarrier(), {
    send: async (type, fields) => successFrames.push([type, fields]),
  });
  const [type, checkpoint] = successFrames.at(-1);
  assert.equal(type, "checkpoint_result");
  assert.equal(checkpoint.mode, "reconcile_client");
  assert.equal("status" in checkpoint, false);
  assert.equal(checkpoint.session_id, "session-1");
  assert.equal(checkpoint.last_event_id, "5");
  assert.equal(checkpoint.data_base64, Buffer.from([2]).toString("base64"));
  assert.equal(successful.sessions.length, 1);

  const fixture = hostFixture(true);
  const service = hostApplication(fixture);
  const sent = [];
  await service.checkpointBarrier(reconcileBarrier(), { send: async (type, fields) => sent.push([type, fields]) });
  const result = sent.at(-1)[1];
  assert.equal("status" in result, false);
  assert.equal(result.session_id, null);
  assert.equal(result.error.code, "checkpoint-invalid");
  assert.equal(result.error.retry, "explicit-model");
  assert.equal(fixture.sessions.length, 0);
});

test("host returns an export barrier error for an unopened session", async () => {
  const fixture = hostFixture();
  const service = hostApplication(fixture);
  const sent = [];
  await service.checkpointBarrier(exportBarrier(), {
    send: async (type, fields) => sent.push([type, fields]),
  });
  assert.equal(sent.length, 1);
  assert.equal(sent[0][0], "checkpoint_result");
  assert.equal(sent[0][1].response_to, 1);
  assert.equal(sent[0][1].error.code, "stale-request");
  assert.match(sent[0][1].error.message, /barrier target session is not open/);
});

test("host retries a failed close without faking success", async () => {
  const fixture = hostFixture();
  let closeAttempts = 0;
  fixture.sessionsApi.closeSession = async () => {
    closeAttempts += 1;
    if (closeAttempts === 1) {
      throw protocolError("local-loop-unavailable", "close failed", { retry: "new-request" });
    }
    fixture.calls.push(["closeSession", "session-1"]);
  };
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });
  await assert.rejects(
    service.closeSession(opened),
    (error) => codeOf(error) === "local-loop-unavailable",
  );
  assert.equal(closeAttempts, 1);
  assert.equal(storageCalls.filter((call) => call[0] === "close").length, 1);
  await assert.rejects(
    service.runTurn({
      session: opened,
      context,
      requestId: "request-2",
      turnId: "turn-2",
      rawRunRequest: new Uint8Array(),
      switchRevision: null,
      signal: new AbortController().signal,
    }),
    (error) => codeOf(error) === "stale-request",
  );
  await service.closeSession(opened);
  assert.equal(closeAttempts, 2);
  assert.equal(storageCalls.filter((call) => call[0] === "close").length, 1);
  await assert.rejects(
    service.runTurn({
      session: opened,
      context,
      requestId: "request-3",
      turnId: "turn-3",
      rawRunRequest: new Uint8Array(),
      switchRevision: null,
      signal: new AbortController().signal,
    }),
    (error) => codeOf(error) === "stale-request",
  );
});

test("host rejects a finish_model_switch reason other than model-switch", async () => {
  const fixture = hostFixture();
  const service = hostApplication(fixture);
  await assert.rejects(
    service.finishModelSwitch(
      { switch_id: "sw", request_id: "r", turn_id: "t", correlation_id: 1, reason: { code: "user", message: "cancel" } },
      { send: async () => {} },
    ),
    /model-switch/,
  );
});

test("reconcile barriers fetch missing blobs through checkpoint_blob frames", async () => {
  const fixture = hostFixture();
  const requests = [];
  let resolverResult = null;
  const backend = {
    ...storageBackend().backend,
    prepareSession: async (input) => {
      resolverResult = await input.blobResolver.getBlob({ hash: "a".repeat(64), signal: input.signal });
      return { sessionId: input.sessionId, status: "ready", error: null };
    },
  };
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const sent = [];
  await service.checkpointBarrier(reconcileBarrier(), {
    send: async (type, fields) => sent.push([type, fields]),
    request: async (type, fields, options) => {
      requests.push([type, fields, options]);
      return { hash: fields.hash, data_base64: Buffer.from("blob").toString("base64") };
    },
  });
  assert.equal(requests.length, 1);
  assert.equal(requests[0][0], "checkpoint_blob");
  assert.deepEqual(requests[0][2].timeout, { code: "checkpoint-blob-timeout", retry: "explicit-model" });
  assert.deepEqual(resolverResult, { status: "found", bytes: Buffer.from("blob") });
  assert.equal("status" in sent.at(-1)[1], false);
});

test("reconcile barriers map blob timeouts to explicit-model checkpoint errors", async () => {
  const fixture = hostFixture();
  let resolverResult = null;
  const backend = {
    ...storageBackend().backend,
    prepareSession: async (input) => {
      resolverResult = await input.blobResolver.getBlob({ hash: "a".repeat(64), signal: input.signal });
      return {
        sessionId: input.sessionId,
        status: "error",
        error: { code: "checkpoint-blob-timeout", message: "blob timed out", retry: "never" },
      };
    },
  };
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const sent = [];
  await service.checkpointBarrier(reconcileBarrier(), {
    send: async (type, fields) => sent.push([type, fields]),
    request: async () => {
      throw protocolError("checkpoint-blob-timeout", "blob timed out");
    },
  });
  assert.equal(resolverResult.status, "timeout");
  const result = sent.at(-1)[1];
  assert.equal("status" in result, false);
  assert.equal(result.error.code, "checkpoint-blob-timeout");
  assert.equal(result.error.retry, "explicit-model");
  assert.equal(fixture.sessions.length, 0);
});

function runMessage() {
  return new runtime.AgentClientMessage({
    message: {
      case: "runRequest",
      value: new runtime.AgentRunRequest({
        conversationState: new runtime.ConversationStateStructure(),
        action: new runtime.ConversationAction({}),
      }),
    },
  });
}

function runFrame(turnId, sessionId = "session-1") {
  return {
    correlation_id: 1,
    request_id: "request-1",
    session_id: sessionId,
    turn_id: turnId,
    data_base64: Buffer.from(runMessage().toBinary()).toString("base64"),
  };
}

function runService(options = {}) {
  return createRunService({
    serveRun: runtime.serveRun,
    createContext: runtime.createContext,
    hostedSessionRunner: options.hostedSessionRunner || { run: async () => {} },
    codecs: { AgentClientMessage: runtime.AgentClientMessage, AgentServerMessage: runtime.AgentServerMessage },
    ...options,
  });
}

test("run service delegates to real serveRun and completes a valid turn", async () => {
  const runner = [];
  const service = runService({
    hostedSessionRunner: {
      run: async (args) => {
        runner.push(args);
      },
    },
  });
  const sent = [];
  const handle = await service.startTurn(runFrame("turn-1"), {
    send: async (type, fields) => sent.push([type, fields]),
    sendError: async (error, fields) => sent.push(["error", { code: error.code, fields }]),
  });
  await handle.settled;
  assert.equal(runner.length, 1);
  assert.ok(runner[0].initialHistory instanceof Uint8Array);
  assert.equal(sent[0][0], "turn_admission");
  assert.equal(sent[0][1].status, "accepted");
  assert.equal(sent[1][0], "server_message");
  assert.equal(sent.at(-1)[0], "turn_end");
  assert.equal(sent.at(-1)[1].outcome, "completed");
  assert.equal(sent.at(-1)[1].reason, "completed");
  assert.equal(sent.at(-1)[1].error, null);
  await service.close();
});

test("run service keeps event ids monotonic across turns in one session", async () => {
  const service = runService();
  const sent = [];
  const io = { send: async (type, fields) => sent.push([type, fields]) };
  for (const turnId of ["turn-1", "turn-2"]) {
    const handle = await service.startTurn(runFrame(turnId), io);
    await handle.settled;
  }
  assert.deepEqual(
    sent.filter(([, fields]) => fields.event_id !== undefined).map(([, fields]) => fields.event_id),
    ["1", "2", "3", "4"],
  );
  await service.close();
});

test("run service allows concurrent turns in different sessions", async () => {
  const releases = [];
  const bothStarted = Promise.withResolvers();
  const service = runService({
    hostedSessionRunner: {
      run: () =>
        new Promise((resolve) => {
          releases.push(resolve);
          if (releases.length === 2) bothStarted.resolve();
        }),
    },
  });
  const io = { send: async () => {} };
  const first = await service.startTurn(runFrame("turn-1", "session-1"), io);
  const second = await service.startTurn(runFrame("turn-2", "session-2"), io);
  await bothStarted.promise;
  assert.equal(releases.length, 2);
  for (const release of releases) release();
  await Promise.all([first.settled, second.settled]);
  await service.close();
});

test("run service close settles an active turn with a cancelled terminal", async () => {
  const started = Promise.withResolvers();
  const service = runService({
    hostedSessionRunner: {
      run: ({ ctx }) =>
        new Promise((_resolve, reject) => {
          started.resolve();
          const fail = () => reject(Object.assign(new Error("aborted"), { code: "request-cancelled" }));
          if (ctx.signal.aborted) fail();
          else ctx.signal.addEventListener("abort", fail, { once: true });
        }),
    },
  });
  const sent = [];
  const handle = await service.startTurn(runFrame("turn-close"), {
    send: async (type, fields) => sent.push([type, fields]),
    sendError: async (error) => sent.push(["error", { code: error.code }]),
  });
  await started.promise;
  await service.close({ code: "shutdown", message: "test" });
  const terminal = sent.filter(([type]) => type === "turn_end").at(-1);
  assert.equal(terminal[1].outcome, "cancelled");
  assert.equal(terminal[1].reason, "shutdown");
  assert.equal(terminal[1].error.code, "request-cancelled");
  assert.equal(sent.filter(([type]) => type === "error").length, 0);
  await handle.settled;
});

test("run service rejects a stale client message and settles close", async () => {
  const service = runService();
  const io = { send: async () => {}, sendError: async () => {} };
  const handle = await service.startTurn(runFrame("turn-1"), io);
  await assert.rejects(
    service.pushClientMessage(
      { request_id: "other", session_id: "session-1", turn_id: "turn-1", data_base64: "" },
      io,
    ),
    (error) => codeOf(error) === "stale-request",
  );
  await assert.rejects(
    service.pushClientMessage(
      { request_id: "request-1", session_id: "other-session", turn_id: "turn-1", data_base64: "" },
      io,
    ),
    (error) => codeOf(error) === "stale-request",
  );
  await handle.settled;
  await service.close();
});

test("run service reports a non-cancelled failure only through turn_end", async () => {
  const service = runService({
    hostedSessionRunner: {
      run: async () => {
        throw new Error("provider exploded");
      },
    },
  });
  const sent = [];
  const handle = await service.startTurn(runFrame("turn-fail"), {
    send: async (type, fields) => sent.push([type, fields]),
    sendError: async (error) => sent.push(["error", { code: error.code }]),
  });
  await handle.settled;
  const terminals = sent.filter(([type]) => type === "turn_end");
  assert.equal(terminals.length, 1);
  assert.equal(terminals[0][1].outcome, "error");
  assert.equal(terminals[0][1].error.code, "internal");
  assert.equal(sent.some(([type]) => type === "error"), false);
  await service.close();
});

test("run service rejects duplicate turn ids and model-switch run_cancel", async () => {
  const service = runService({
    hostedSessionRunner: {
      run: ({ ctx }) =>
        new Promise((_resolve, reject) => {
          const fail = () => reject(Object.assign(new Error("aborted"), { code: "request-cancelled" }));
          if (ctx.signal.aborted) fail();
          else ctx.signal.addEventListener("abort", fail, { once: true });
        }),
    },
  });
  const sent = [];
  const io = { send: async (type, fields) => sent.push([type, fields]), sendError: async () => {} };
  const handle = await service.startTurn(runFrame("turn-1", "session-1"), io);
  const duplicate = await service.startTurn(runFrame("turn-1", "session-2"), io);
  assert.equal(duplicate.admitted, false);
  assert.equal(sent.filter(([type]) => type === "turn_admission").at(-1)[1].status, "rejected");
  await assert.rejects(
    service.cancelRun(
      { correlation_id: 2, request_id: "request-1", turn_id: "turn-1", reason: { code: "model-switch", message: "switch" } },
      io,
    ),
    /finish_model_switch/,
  );
  await service.close();
  const settlement = await handle.settled;
  const terminals = sent.filter(([type, fields]) => type === "turn_end" && fields.turn_id === "turn-1");
  assert.equal(terminals.length, 1);
  assert.equal(settlement.turnId, "turn-1");
  assert.equal(terminals[0][1].request_id, settlement.requestId);
  assert.equal(terminals[0][1].outcome, settlement.outcome);
});

function inferenceTransport(overrides = {}) {
  const calls = [];
  const transport = {
    request: async (type, fields, options) => {
      calls.push([type, fields, options?.expectedType]);
      if (type === "inference_run_request") return { data_base64: Buffer.from("ready").toString("base64") };
      if (type === "inference_cancel") return { status: "cancelled" };
      if (type === "inference_finish") return { status: "finished", cancelled_invocation_ids: ["a"] };
      throw new Error(`unexpected request ${type}`);
    },
    stream: async function* (type, fields, signal) {
      calls.push([type, fields.wire_invocation_id, "stream"]);
      yield { data_base64: Buffer.from("chunk-1").toString("base64"), end: false };
      if (!signal.aborted) yield { data_base64: Buffer.from("chunk-2").toString("base64"), end: true };
    },
    ...overrides,
  };
  return { transport, calls };
}

test("inference uses ack frames for run-ready, cancel, and finish", async () => {
  const { transport, calls } = inferenceTransport();
  const bridge = createInferenceBridge({ transport });
  const ready = await bridge.runReady({
    run: runIdentity,
    context,
    request: new Uint8Array([1]),
    signal: new AbortController().signal,
  });
  assert.equal(ready.toString(), "ready");
  const chunks = [];
  for await (const chunk of bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-1",
    request: new Uint8Array([2]),
    signal: new AbortController().signal,
  })) {
    chunks.push(chunk.toString());
  }
  assert.deepEqual(chunks, ["chunk-1", "chunk-2"]);
  const finish = await bridge.finishRun(runIdentity);
  assert.deepEqual(finish, {
    inferenceRunId: "run-1",
    status: "finished",
    cancelledInvocationIds: ["a"],
  });
  const repeatedFinish = await bridge.finishRun(runIdentity);
  assert.equal(repeatedFinish, finish);
  assert.equal(calls.filter((call) => call[0] === "inference_finish").length, 1);
  assert.ok(calls.some((call) => call[0] === "inference_run_request" && call[2] === "inference_run_ready"));
  assert.ok(calls.some((call) => call[0] === "inference_finish" && call[2] === "inference_finish_result"));
  await assert.rejects(
    bridge.invoke({ run: runIdentity, wireInvocationId: "wire-2", request: new Uint8Array(), signal: new AbortController().signal }).next(),
    (error) => codeOf(error) === "invocation-finished",
  );
});

test("inference rejects an unknown cancellation", async () => {
  const bridge = createInferenceBridge({ transport: inferenceTransport().transport });
  await assert.rejects(
    bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "missing" }),
    (error) => codeOf(error) === "invocation-not-found",
  );
});

test("inference propagates cancel and finish ack failures with non-fatal deadlines", async () => {
  const calls = [];
  const transport = {
    request: async (type, _fields, options) => {
      calls.push([type, options]);
      if (type === "inference_run_request") return { data_base64: "" };
      throw protocolError("protocol-error", "ack failed", { retry: "never" });
    },
    stream: async function* (_type, _fields, signal) {
      yield { data_base64: "", end: false };
      await new Promise((resolve) => {
        if (signal.aborted) resolve();
        else signal.addEventListener("abort", resolve, { once: true });
      });
    },
  };
  const bridge = createInferenceBridge({ transport });
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array(), signal: new AbortController().signal });
  const iterator = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-ack",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  await iterator.next();
  await assert.rejects(
    bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-ack" }),
    /ack failed/,
  );
  await assert.rejects(bridge.finishRun(runIdentity), /ack failed/);
  await iterator.next().catch(() => {});
  await bridge.closeLifecycle();
  const ackCalls = calls.filter(([type]) => type !== "inference_run_request");
  assert.equal(ackCalls.length, 2);
  for (const [, options] of calls) {
    assert.deepEqual(options.timeout, { code: "protocol-error", retry: "never", fatal: false });
  }
});

test("inference retries a failed cancel ack on the same invocation", async () => {
  let cancelAttempts = 0;
  const transport = {
    request: async (type) => {
      if (type === "inference_run_request") return { data_base64: Buffer.from("ready").toString("base64") };
      if (type === "inference_cancel") {
        cancelAttempts += 1;
        if (cancelAttempts === 1) throw protocolError("protocol-error", "cancel ack timed out");
        return { status: "cancelled" };
      }
      if (type === "inference_finish") return { status: "finished", cancelled_invocation_ids: [] };
      throw new Error(`unexpected request ${type}`);
    },
    stream: async function* (_type, _fields, signal) {
      yield { data_base64: Buffer.from("first").toString("base64"), end: false };
      await new Promise((_resolve, reject) => {
        const fail = () => reject(Object.assign(new Error("aborted"), { code: "request-cancelled" }));
        if (signal.aborted) fail();
        else signal.addEventListener("abort", fail, { once: true });
      });
    },
  };
  const bridge = createInferenceBridge({ transport });
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array(), signal: new AbortController().signal });
  const iterator = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-retry",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  await iterator.next();
  await assert.rejects(
    bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-retry" }),
    /cancel ack timed out/,
  );
  assert.equal(cancelAttempts, 1);
  const retried = await bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-retry" });
  assert.deepEqual(retried, { wireInvocationId: "wire-retry", status: "cancelled" });
  assert.equal(cancelAttempts, 2);
  const repeated = await bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-retry" });
  assert.deepEqual(repeated, { wireInvocationId: "wire-retry", status: "already_cancelled" });
  assert.equal(cancelAttempts, 2);
  await iterator.next().catch(() => {});
  await bridge.finishRun(runIdentity);
});

test("inference shares one cancel ack for concurrent cancellations", async () => {
  let cancelCalls = 0;
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const transport = {
    request: async (type) => {
      if (type === "inference_run_request") return { data_base64: "" };
      if (type === "inference_cancel") {
        cancelCalls += 1;
        started.resolve();
        await release.promise;
        return { status: "cancelled" };
      }
      if (type === "inference_finish") return { status: "finished", cancelled_invocation_ids: [] };
      throw new Error(`unexpected request ${type}`);
    },
    stream: async function* (_type, _fields, signal) {
      await new Promise((_resolve, reject) => {
        const fail = () => reject(Object.assign(new Error("aborted"), { code: "request-cancelled" }));
        if (signal.aborted) fail();
        else signal.addEventListener("abort", fail, { once: true });
      });
    },
  };
  const bridge = createInferenceBridge({ transport });
  await bridge.runReady({ run: runIdentity, context, request: new Uint8Array(), signal: new AbortController().signal });
  const iterator = bridge.invoke({
    run: runIdentity,
    wireInvocationId: "wire-shared",
    request: new Uint8Array(),
    signal: new AbortController().signal,
  });
  const pending = iterator.next();
  pending.catch(() => {});
  const first = bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-shared" });
  const second = bridge.cancelInvocation({ run: runIdentity, wireInvocationId: "wire-shared" });
  await started.promise;
  release.resolve();
  const [a, b] = await Promise.all([first, second]);
  assert.equal(cancelCalls, 1);
  assert.equal(a, b);
  assert.deepEqual(a, { wireInvocationId: "wire-shared", status: "cancelled" });
  await bridge.finishRun(runIdentity);
});

test("agent tools use agent_tool_request frames and fail XSearch", async () => {
  const calls = [];
  const search = Buffer.from([0x12, 0x00]);
  const fetch = Buffer.from([0x0a, 0x00]);
  const client = createAgentToolsClient({
    transport: {
      request: async (type, fields) => {
        calls.push([type, fields.tool]);
        return {
          data_base64: (fields.tool === "web_search" ? search : fetch).toString("base64"),
          error: null,
        };
      },
    },
  });
  assert.deepEqual(await client.runWebSearch({ toBinary: () => Buffer.from([0x0a, 0x01, 0x71]) }), {
    documents: [{ url: "", title: "", text: "" }],
  });
  assert.deepEqual(await client.runWebFetch({ toBinary: () => Buffer.from([0x0a, 0x01, 0x75]) }), {
    result: { case: "success", value: { content: "" } },
  });
  await assert.rejects(client.runXSearch(), (error) => codeOf(error) === "unsupported-tool");
  assert.deepEqual(calls, [
    ["agent_tool_request", "web_search"],
    ["agent_tool_request", "web_fetch"],
  ]);

  const failing = createAgentToolsClient({
    transport: {
      request: async () => ({
        data_base64: null,
        error: { code: "protocol-error", message: "no", retry: "never" },
      }),
    },
  });
  await assert.rejects(
    failing.runWebSearch({ toBinary: () => Buffer.from([0x0a, 0x01, 0x71]) }),
    (error) => codeOf(error) === "protocol-error",
  );
});

function turnIdentity(turnId = "turn-1", sessionId = "session-1") {
  return { lifecycleId, sessionId, requestId: "request-1", turnId };
}

test("host serializes concurrent opens for the same session", async () => {
  const fixture = hostFixture();
  const { backend, calls: storageCalls } = storageBackend();
  const prepareGate = Promise.withResolvers();
  const release = Promise.withResolvers();
  backend.prepareSession = async (input) => {
    storageCalls.push(["prepare", input.sessionId]);
    prepareGate.resolve();
    await release.promise;
    return { sessionId: input.sessionId, status: "ready", error: null };
  };
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const first = service.openSession({ prepare: prepareInput(), context });
  const second = service.openSession({ prepare: prepareInput(), context });
  await prepareGate.promise;
  await assert.rejects(second, (error) => codeOf(error) === "protocol-error");
  release.resolve();
  assert.equal((await first).sessionId, "session-1");
  assert.equal(storageCalls.filter(([name]) => name === "prepare").length, 1);
  assert.equal(storageCalls.filter(([name]) => name === "consume").length, 1);
  assert.equal(fixture.calls.filter(([name]) => name === "create").length, 1);
});

test("host shares a failed concurrent open and allows a retry", async () => {
  const fixture = hostFixture();
  const { backend, calls: storageCalls } = storageBackend();
  const prepareGate = Promise.withResolvers();
  const release = Promise.withResolvers();
  let attempts = 0;
  backend.prepareSession = async (input) => {
    attempts += 1;
    storageCalls.push(["prepare", input.sessionId]);
    if (attempts === 1) {
      prepareGate.resolve();
      await release.promise;
      throw protocolError("local-loop-unavailable", "prepare failed", { retry: "new-request" });
    }
    return { sessionId: input.sessionId, status: "ready", error: null };
  };
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const first = service.openSession({ prepare: prepareInput(), context });
  const second = service.openSession({ prepare: prepareInput(), context });
  await prepareGate.promise;
  await assert.rejects(second, (error) => codeOf(error) === "protocol-error");
  release.resolve();
  await assert.rejects(first, (error) => codeOf(error) === "local-loop-unavailable");
  assert.equal(fixture.calls.filter(([name]) => name === "create").length, 0);
  const opened = await service.openSession({ prepare: prepareInput(), context });
  assert.equal(opened.sessionId, "session-1");
  assert.equal(attempts, 2);
  assert.equal(fixture.calls.filter(([name]) => name === "create").length, 1);
});

test("host keeps concurrent opens for different sessions independent", async () => {
  const fixture = hostFixture();
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const [first, second] = await Promise.all([
    service.openSession({ prepare: prepareInput(), context }),
    service.openSession({
      prepare: prepareInput({ sessionId: "session-2" }),
      context: { ...context, sessionId: "session-2" },
    }),
  ]);
  assert.equal(first.sessionId, "session-1");
  assert.equal(second.sessionId, "session-2");
  assert.equal(storageCalls.filter(([name]) => name === "prepare").length, 2);
  assert.equal(fixture.calls.filter(([name]) => name === "create").length, 2);
});

test("host shares one close promise for concurrent closeSession calls", async () => {
  const fixture = hostFixture();
  const openGate = Promise.withResolvers();
  const release = Promise.withResolvers();
  fixture.sessionsApi.closeSession = async () => {
    fixture.calls.push(["closeSession", "session-1"]);
    openGate.resolve();
    await release.promise;
  };
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });
  const first = service.closeSession(opened);
  const second = service.closeSession(opened);
  await openGate.promise;
  release.resolve();
  await Promise.all([first, second]);
  assert.equal(fixture.calls.filter(([name]) => name === "closeSession").length, 1);
  assert.equal(storageCalls.filter(([name]) => name === "close").length, 1);
});

test("host shares a failed concurrent close and retries only the failed stage", async () => {
  const fixture = hostFixture();
  const closeGate = Promise.withResolvers();
  const release = Promise.withResolvers();
  let closeCalls = 0;
  fixture.sessionsApi.closeSession = async () => {
    closeCalls += 1;
    fixture.calls.push(["closeSession", "session-1"]);
    closeGate.resolve();
    await release.promise;
    if (closeCalls === 1) {
      throw protocolError("local-loop-unavailable", "hosted close failed", { retry: "new-request" });
    }
  };
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });
  const first = service.closeSession(opened);
  const second = service.closeSession(opened);
  await closeGate.promise;
  release.resolve();
  await assert.rejects(first, (error) => codeOf(error) === "local-loop-unavailable");
  await assert.rejects(second, (error) => codeOf(error) === "local-loop-unavailable");
  assert.equal(closeCalls, 1);
  assert.equal(storageCalls.filter(([name]) => name === "close").length, 1);
  await service.closeSession(opened);
  assert.equal(closeCalls, 2);
  assert.equal(storageCalls.filter(([name]) => name === "close").length, 1);
});

test("host shares one cancel promise for concurrent cancelTurn calls", async () => {
  const fixture = hostFixture();
  fixture.sessionsApi.runTurn = async (input) => ({
    events: (async function* () {})(),
    settled: new Promise(() => {}),
  });
  const cancelGate = Promise.withResolvers();
  const release = Promise.withResolvers();
  let cancelCalls = 0;
  fixture.sessionsApi.cancelTurn = async (identity) => {
    cancelCalls += 1;
    cancelGate.resolve();
    await release.promise;
    return {
      status: "cancelled",
      requestId: identity.requestId,
      turnId: identity.turnId,
      usage: null,
      error: { code: "request-cancelled", message: "x", retry: "never" },
    };
  };
  const { backend } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });
  await service.runTurn({
    session: opened,
    context,
    requestId: "request-1",
    turnId: "turn-1",
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: new AbortController().signal,
  });
  const first = service.cancelTurn(turnIdentity(), { code: "user", message: "cancel" });
  const second = service.cancelTurn(turnIdentity(), { code: "user", message: "cancel" });
  await cancelGate.promise;
  release.resolve();
  const [a, b] = await Promise.all([first, second]);
  assert.equal(cancelCalls, 1);
  assert.equal(a, b);
  assert.equal(a.status, "cancelled");
});

test("host closeLifecycle rejects new work and caches the close result", async () => {
  const fixture = hostFixture();
  let backendCloseCalls = 0;
  fixture.sessionsApi.closeLifecycle = async () => {
    backendCloseCalls += 1;
  };
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });
  const reason = { code: "shutdown", message: "test" };
  const first = service.closeLifecycle(reason);
  const second = service.closeLifecycle(reason);
  assert.equal(first, second);
  await Promise.all([first, second]);
  assert.equal(backendCloseCalls, 1);
  assert.equal(fixture.calls.filter(([name]) => name === "closeSession").length, 1);
  assert.equal(storageCalls.filter(([name]) => name === "close").length, 1);
  assert.equal(service.closeLifecycle(reason), first);

  await assert.rejects(
    service.openSession({ prepare: prepareInput(), context }),
    (error) => codeOf(error) === "shutdown-in-progress",
  );
  await assert.rejects(
    service.runTurn({
      session: opened,
      context,
      requestId: "request-2",
      turnId: "turn-2",
      rawRunRequest: new Uint8Array(),
      switchRevision: null,
      signal: new AbortController().signal,
    }),
    (error) => codeOf(error) === "shutdown-in-progress",
  );
  const sent = [];
  const io = { send: async (type, fields) => sent.push([type, fields]) };
  await assert.rejects(
    service.checkpointBarrier(exportBarrier(), io),
    (error) => codeOf(error) === "shutdown-in-progress",
  );
  await assert.rejects(
    service.checkpointBarrier(reconcileBarrier(), io),
    (error) => codeOf(error) === "shutdown-in-progress",
  );
  await assert.rejects(
    service.finishModelSwitch(
      {
        switch_id: "switch-1",
        request_id: "request-2",
        turn_id: "turn-2",
        correlation_id: 2,
        reason: { code: "model-switch", message: "switch" },
      },
      io,
    ),
    (error) => codeOf(error) === "shutdown-in-progress",
  );
  assert.equal(sent.length, 0);
});

test("host closeLifecycle waits for and closes an in-flight open", async () => {
  const fixture = hostFixture();
  const { backend, calls: storageCalls } = storageBackend();
  const prepareGate = Promise.withResolvers();
  const release = Promise.withResolvers();
  backend.prepareSession = async (input) => {
    prepareGate.resolve();
    await release.promise;
    return { sessionId: input.sessionId, status: "ready", error: null };
  };
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opening = service.openSession({ prepare: prepareInput(), context });
  await prepareGate.promise;
  const closing = service.closeLifecycle({ code: "shutdown", message: "test" });
  release.resolve();
  const opened = await opening;
  await closing;
  assert.equal(opened.sessionId, "session-1");
  assert.equal(fixture.calls.filter(([name]) => name === "create").length, 1);
  assert.equal(fixture.calls.filter(([name]) => name === "closeSession").length, 1);
  assert.equal(storageCalls.filter(([name]) => name === "close").length, 1);
});

test("host closeLifecycle caches a failed close without repeating backend work", async () => {
  const fixture = hostFixture();
  let backendCloseCalls = 0;
  fixture.sessionsApi.closeLifecycle = async () => {
    backendCloseCalls += 1;
    throw protocolError("local-loop-unavailable", "backend close failed", { retry: "new-request" });
  };
  const { backend } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  await service.openSession({ prepare: prepareInput(), context });
  const first = service.closeLifecycle({ code: "shutdown", message: "test" });
  await assert.rejects(first, (error) => codeOf(error) === "local-loop-unavailable");
  const second = service.closeLifecycle({ code: "shutdown", message: "test" });
  await assert.rejects(second, (error) => codeOf(error) === "local-loop-unavailable");
  assert.equal(backendCloseCalls, 1);
});

test("turn close and transport close share one host-session lifecycle close", async () => {
  const fixture = hostFixture();
  const closes = [];
  fixture.sessionsApi.closeLifecycle = async () => closes.push("hostedLifecycle");
  const backend = {
    ...storageBackend().backend,
    closeLifecycle: async () => closes.push("storageLifecycle"),
  };
  const turns = createTurnOwner({
    lifecycleId,
    sessions: fixture.sessionsApi,
    storage: createHostStorage({ backend }),
  });
  const service = createTransportApplication({ turns, barrier: fixture.barrier, switches: fixture.switches });
  await turns.openSession({ prepare: prepareInput(), context });
  turns.beginClose();
  await turns.closeTurns({ code: "shutdown", message: "test" });
  const closing = service.closeLifecycle({ code: "shutdown", message: "test" });
  assert.equal(service.closeLifecycle({ code: "shutdown", message: "test" }), closing);
  assert.equal(turns.closeLifecycle({ code: "shutdown", message: "test" }), closing);
  await closing;
  await turns.closeLifecycle({ code: "shutdown", message: "test" });
  assert.deepEqual(closes, ["hostedLifecycle", "storageLifecycle"]);
  assert.equal(fixture.calls.filter(([name]) => name === "closeSession").length, 1);
});

test("host closeSession stops before handles when cancelTurn fails", async () => {
  const fixture = hostFixture();
  fixture.sessionsApi.runTurn = async (input) => ({
    events: (async function* () {})(),
    settled: new Promise(() => {}),
  });
  let cancelCalls = 0;
  let cancelFails = true;
  fixture.sessionsApi.cancelTurn = async (identity) => {
    cancelCalls += 1;
    if (cancelFails) {
      throw protocolError("local-loop-unavailable", "cancel failed", { retry: "new-request" });
    }
    return {
      status: "cancelled",
      requestId: identity.requestId,
      turnId: identity.turnId,
      usage: null,
      error: { code: "request-cancelled", message: "x", retry: "never" },
    };
  };
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });
  await service.runTurn({
    session: opened,
    context,
    requestId: "request-1",
    turnId: "turn-1",
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: new AbortController().signal,
  });
  await assert.rejects(
    service.closeSession(opened),
    (error) => codeOf(error) === "local-loop-unavailable",
  );
  assert.equal(cancelCalls, 1);
  assert.equal(fixture.calls.filter(([name]) => name === "closeSession").length, 0);
  assert.equal(storageCalls.filter(([name]) => name === "close").length, 0);

  cancelFails = false;
  await service.closeSession(opened);
  assert.equal(cancelCalls, 2);
  assert.equal(fixture.calls.filter(([name]) => name === "closeSession").length, 1);
  assert.equal(storageCalls.filter(([name]) => name === "close").length, 1);
});

test("host closeSession proceeds when cancel reports the turn already settled", async () => {
  const fixture = hostFixture();
  fixture.sessionsApi.runTurn = async (input) => ({
    events: (async function* () {})(),
    settled: new Promise(() => {}),
  });
  fixture.sessionsApi.cancelTurn = async () => {
    throw protocolError("stale-request", "turn already settled");
  };
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });
  await service.runTurn({
    session: opened,
    context,
    requestId: "request-1",
    turnId: "turn-1",
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: new AbortController().signal,
  });
  await service.closeSession(opened);
  assert.equal(fixture.calls.filter(([name]) => name === "closeSession").length, 1);
  assert.equal(storageCalls.filter(([name]) => name === "close").length, 1);
});

test("reconcile blob resolver does not send an already aborted blob request", async () => {
  const fixture = hostFixture();
  const controller = new AbortController();
  controller.abort();
  let resolverResult = null;
  const backend = {
    ...storageBackend().backend,
    prepareSession: async (input) => {
      resolverResult = await input.blobResolver.getBlob({ hash: "a".repeat(64), signal: controller.signal });
      return { sessionId: input.sessionId, status: "ready", error: null };
    },
  };
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const requests = [];
  await service.checkpointBarrier(reconcileBarrier(), {
    send: async () => {},
    request: async (...args) => {
      requests.push(args);
      return { hash: "a".repeat(64), data_base64: "" };
    },
  });
  assert.equal(requests.length, 0);
  assert.equal(resolverResult.status, "error");
});

test("reconcile blob resolver discards a late result after its signal aborts", async () => {
  const fixture = hostFixture();
  const controller = new AbortController();
  const requestStarted = Promise.withResolvers();
  const resolverDone = Promise.withResolvers();
  let resolverResult = null;
  const backend = {
    ...storageBackend().backend,
    prepareSession: async (input) => {
      resolverResult = await input.blobResolver.getBlob({ hash: "a".repeat(64), signal: controller.signal });
      resolverDone.resolve();
      return { sessionId: input.sessionId, status: "ready", error: null };
    },
  };
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const pending = service.checkpointBarrier(reconcileBarrier(), {
    send: async () => {},
    request: async (_type, fields, options) => {
      requestStarted.resolve();
      await new Promise((resolve) => {
        if (options.signal.aborted) resolve();
        else options.signal.addEventListener("abort", resolve, { once: true });
      });
      return { hash: fields.hash, data_base64: Buffer.from("late").toString("base64") };
    },
  });
  await requestStarted.promise;
  controller.abort();
  await resolverDone.promise;
  assert.equal(resolverResult.status, "error");
  await pending;
});

test("closeLifecycle aborts an in-flight reconcile prepare signal", async () => {
  const fixture = hostFixture();
  const captured = Promise.withResolvers();
  let prepareSignal = null;
  fixture.barrier = {
    checkpointBarrier: async (input) => {
      prepareSignal = input.open.prepare.signal;
      captured.resolve();
      await new Promise((resolve) => {
        if (prepareSignal.aborted) resolve();
        else prepareSignal.addEventListener("abort", resolve, { once: true });
      });
      return {
        mode: "reconcile_client",
        session: null,
        snapshot: null,
        error: { code: "request-cancelled", message: "cancelled", retry: "never" },
      };
    },
  };
  const { backend } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const sent = [];
  const pending = service.checkpointBarrier(reconcileBarrier(), {
    send: async (type, fields) => sent.push([type, fields]),
    request: async () => ({ hash: "a".repeat(64), data_base64: "" }),
  });
  await captured.promise;
  await service.closeLifecycle({ code: "shutdown", message: "test" });
  assert.equal(prepareSignal.aborted, true);
  await pending;
  assert.equal("status" in sent.at(-1)[1], false);
});
test("a late settlement from an old turn cannot delete the new active turn", async () => {
  const fixture = hostFixture();
  const settlements = new Map();
  fixture.sessionsApi.runTurn = async (input) => {
    const deferred = Promise.withResolvers();
    settlements.set(input.turnId, deferred);
    return { events: (async function* () {})(), settled: deferred.promise };
  };
  fixture.sessionsApi.cancelTurn = async (identity) => ({
    status: "cancelled",
    requestId: identity.requestId,
    turnId: identity.turnId,
    usage: null,
    error: { code: "request-cancelled", message: "x", retry: "never" },
  });
  const { backend } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });
  await service.runTurn({
    session: opened,
    context,
    requestId: "request-1",
    turnId: "turn-1",
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: new AbortController().signal,
  });
  await service.cancelTurn(turnIdentity("turn-1"), { code: "user", message: "cancel" });
  await service.runTurn({
    session: opened,
    context,
    requestId: "request-2",
    turnId: "turn-2",
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: new AbortController().signal,
  });
  settlements.get("turn-1").resolve({
    status: "cancelled",
    requestId: "request-1",
    turnId: "turn-1",
    usage: null,
    error: { code: "request-cancelled", message: "x", retry: "never" },
  });
  await Promise.resolve();
  await assert.rejects(
    service.runTurn({
      session: opened,
      context,
      requestId: "request-3",
      turnId: "turn-3",
      rawRunRequest: new Uint8Array(),
      switchRevision: null,
      signal: new AbortController().signal,
    }),
    (error) => codeOf(error) === "protocol-error",
  );
  settlements.get("turn-2").resolve({
    status: "completed",
    requestId: "request-2",
    turnId: "turn-2",
    usage: null,
    error: null,
  });
  await Promise.resolve();
});

function runInput(session, turnId, requestId = "request-1") {
  return {
    session,
    context,
    requestId,
    turnId,
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: new AbortController().signal,
  };
}

function completedSettlement(requestId, turnId) {
  return { status: "completed", requestId, turnId, usage: null, error: null };
}

function cancelledSettlement(requestId, turnId) {
  return {
    status: "cancelled",
    requestId,
    turnId,
    usage: null,
    error: { code: "request-cancelled", message: "cancelled", retry: "never" },
  };
}

test("host settles a turn cancelled before sessions.runTurn returns", async () => {
  const fixture = hostFixture();
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const backendSettled = Promise.withResolvers();
  const secondSettled = Promise.withResolvers();
  fixture.sessionsApi.runTurn = async (input) => {
    fixture.calls.push(["run", input.turnId]);
    started.resolve();
    await release.promise;
    return { events: (async function* () {})(), settled: backendSettled.promise };
  };
  const { backend } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });

  const running = service.runTurn(runInput(opened, "turn-1"));
  await started.promise;
  const cancelled = await service.cancelTurn(turnIdentity("turn-1"), { code: "user", message: "cancel" });
  assert.equal(cancelled.status, "cancelled");
  release.resolve();
  const turn = await running;
  assert.equal(await Promise.race([turn.settled, Promise.resolve("pending")]), cancelled);
  assert.equal(await service.cancelTurn(turnIdentity("turn-1"), { code: "user", message: "cancel" }), cancelled);
  assert.equal(fixture.calls.filter(([name]) => name === "cancel").length, 1);

  fixture.sessionsApi.runTurn = async (input) => {
    return { events: (async function* () {})(), settled: secondSettled.promise };
  };
  const next = await service.runTurn(runInput(opened, "turn-2", "request-2"));
  backendSettled.resolve(completedSettlement("request-1", "turn-1"));
  await Promise.resolve();
  assert.equal(await turn.settled, cancelled);
  assert.equal(await service.cancelTurn(turnIdentity("turn-1"), { code: "user", message: "cancel" }), cancelled);
  await assert.rejects(
    service.runTurn(runInput(opened, "turn-3", "request-3")),
    (error) => codeOf(error) === "protocol-error",
  );
  secondSettled.resolve(completedSettlement("request-2", "turn-2"));
  assert.equal((await next.settled).status, "completed");
});

test("host keeps a new turn when a cancel for the old turn settles late", async () => {
  const fixture = hostFixture();
  const settlements = new Map();
  const cancelStarted = Promise.withResolvers();
  const releaseCancel = Promise.withResolvers();
  fixture.sessionsApi.runTurn = async (input) => {
    const deferred = Promise.withResolvers();
    settlements.set(input.turnId, deferred);
    return { events: (async function* () {})(), settled: deferred.promise };
  };
  fixture.sessionsApi.cancelTurn = async (identity) => {
    fixture.calls.push(["cancel", identity.turnId]);
    cancelStarted.resolve();
    await releaseCancel.promise;
    return cancelledSettlement(identity.requestId, identity.turnId);
  };
  const { backend } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });

  await service.runTurn(runInput(opened, "turn-1"));
  const cancelling = service.cancelTurn(turnIdentity("turn-1"), { code: "user", message: "cancel" });
  await cancelStarted.promise;
  settlements.get("turn-1").resolve(cancelledSettlement("request-1", "turn-1"));
  await Promise.resolve();

  const second = await service.runTurn(runInput(opened, "turn-2", "request-2"));
  releaseCancel.resolve();
  const late = await cancelling;
  assert.equal(late.turnId, "turn-1");
  await assert.rejects(
    service.runTurn(runInput(opened, "turn-3", "request-3")),
    (error) => codeOf(error) === "protocol-error",
  );
  settlements.get("turn-2").resolve(completedSettlement("request-2", "turn-2"));
  assert.equal((await second.settled).status, "completed");
  const third = await service.runTurn(runInput(opened, "turn-3", "request-3"));
  settlements.get("turn-3").resolve(completedSettlement("request-3", "turn-3"));
  assert.equal((await third.settled).status, "completed");
});

test("host releases only its own turn when sessions.runTurn fails late", async () => {
  const fixture = hostFixture();
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  let firstCall = true;
  fixture.sessionsApi.runTurn = async (input) => {
    if (firstCall) {
      firstCall = false;
      started.resolve();
      await release.promise;
      throw protocolError("local-loop-unavailable", "start failed");
    }
    return {
      events: (async function* () {})(),
      settled: Promise.resolve(completedSettlement(input.requestId, input.turnId)),
    };
  };
  const { backend } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });

  const running = service.runTurn(runInput(opened, "turn-1"));
  await started.promise;
  const cancelled = await service.cancelTurn(turnIdentity("turn-1"), { code: "user", message: "cancel" });
  assert.equal(cancelled.status, "cancelled");
  release.resolve();
  await assert.rejects(running, (error) => codeOf(error) === "local-loop-unavailable");

  const second = await service.runTurn(runInput(opened, "turn-2", "request-2"));
  assert.equal((await second.settled).status, "completed");
});

test("host closes and reopens a session while sessions.runTurn is starting", async () => {
  const fixture = hostFixture();
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const backendSettled = Promise.withResolvers();
  fixture.sessionsApi.runTurn = async (input) => {
    fixture.calls.push(["run", input.turnId]);
    started.resolve();
    await release.promise;
    return { events: (async function* () {})(), settled: backendSettled.promise };
  };
  const { backend, calls: storageCalls } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });

  const running = service.runTurn(runInput(opened, "turn-1"));
  await started.promise;
  await service.closeSession(opened);
  release.resolve();
  const turn = await running;
  assert.equal((await turn.settled).status, "cancelled");
  assert.equal(fixture.calls.filter(([name]) => name === "closeSession").length, 1);
  assert.equal(storageCalls.filter(([name]) => name === "close").length, 1);
  await assert.rejects(
    service.runTurn(runInput(opened, "turn-2", "request-2")),
    (error) => codeOf(error) === "stale-request",
  );

  fixture.sessionsApi.runTurn = async (input) => ({
    events: (async function* () {})(),
    settled: Promise.resolve(completedSettlement(input.requestId, input.turnId)),
  });
  const reopened = await service.openSession({ prepare: prepareInput(), context });
  assert.notEqual(reopened, opened);
  const next = await service.runTurn(runInput(reopened, "turn-3", "request-3"));
  assert.equal((await next.settled).status, "completed");
});

test("host keeps one terminal per turn across repeated cancellations", async () => {
  const fixture = hostFixture();
  const settlements = new Map();
  fixture.sessionsApi.runTurn = async (input) => {
    const deferred = Promise.withResolvers();
    settlements.set(input.turnId, deferred);
    return { events: (async function* () {})(), settled: deferred.promise };
  };
  const { backend } = storageBackend();
  const service = hostApplication(fixture, createHostStorage({ backend }));
  const opened = await service.openSession({ prepare: prepareInput(), context });

  for (let index = 1; index <= 25; index += 1) {
    const turnId = `turn-${index}`;
    const requestId = `request-${index}`;
    const turn = await service.runTurn(runInput(opened, turnId, requestId));
    const identity = { ...turnIdentity(turnId), requestId };
    const cancelled = await service.cancelTurn(identity, { code: "user", message: "cancel" });
    assert.equal(await turn.settled, cancelled);
    assert.equal(await service.cancelTurn(identity, { code: "user", message: "cancel" }), cancelled);
    settlements.get(turnId).resolve(completedSettlement(requestId, turnId));
    await Promise.resolve();
    assert.equal(await turn.settled, cancelled);
  }
  assert.equal(fixture.calls.filter(([name]) => name === "cancel").length, 25);
  const final = await service.runTurn(runInput(opened, "turn-final", "request-final"));
  settlements.get("turn-final").resolve(completedSettlement("request-final", "turn-final"));
  assert.equal((await final.settled).status, "completed");
});


test("bridge sends the initial heartbeat first and keeps heartbeats during a pending tool turn", { timeout: 9000 }, async () => {
  const release = Promise.withResolvers();
  const periodic = Promise.withResolvers();
  const messages = [];
  const start = performance.now();
  const service = runService({ hostedSessionRunner: { run: () => release.promise } });
  const turn = await service.startTurn(runFrame("heartbeat-turn"), { send: async (type, fields) => {
    if (type !== "server_message") return;
    const message = runtime.AgentServerMessage.fromBinary(Buffer.from(fields.data_base64, "base64"));
    messages.push({ type: message.message.case === "interactionUpdate" ? message.message.value.message.case : message.message.case, at: performance.now() - start });
    if (messages.filter(message => message.type === "heartbeat").length === 2) periodic.resolve();
  } });
  try {
    await Promise.race([periodic.promise, new Promise((_, reject) => { const timer = setTimeout(() => reject(new Error("second heartbeat missing")), 7500); timer.unref(); })]);
    assert.equal(messages[0].type, "heartbeat");
    assert.ok(messages[0].at < 1000);
    const heartbeats = messages.filter(message => message.type === "heartbeat");
    assert.ok(heartbeats[1].at - heartbeats[0].at >= 4500);
    assert.ok(heartbeats[1].at - heartbeats[0].at < 7500);
  } finally {
    release.resolve();
    await turn.settled;
    await service.close();
  }
});

test("official serveRun ignores an unknown protobuf message while the turn continues", async () => {
  const entered = Promise.withResolvers();
  const release = Promise.withResolvers();
  const service = runService({ hostedSessionRunner: { run: async () => {
    entered.resolve();
    await release.promise;
  } } });
  const frame = runFrame("unknown-client-case");
  const io = { send: async () => {} };
  const turn = await service.startTurn(frame, io);
  await entered.promise;
  // Field 127 is unknown to the pinned AgentClientMessage schema.
  await service.pushClientMessage({ ...frame, data_base64: Buffer.from([0xfa, 0x07, 0x00]).toString("base64") }, io);
  await new Promise(resolve => setImmediate(resolve));
  release.resolve();
  assert.equal((await turn.settled).outcome, "completed");
  await service.close();
});

test("Exec drain shares the cancellation deadline instead of starting another wait", async (t) => {
  t.mock.timers.enable({ apis: ["Date", "setTimeout"] });
  const controller = new AbortController();
  const provider = hostApplication(hostFixture());
  const lease = await provider.acquireTurnLease({
    session: { sessionId: "cancelled-turn" }, requestId: "request", turnId: "turn",
    accessor: { get: () => {} }, signal: controller.signal, pendingExecIds: () => [7],
  });
  controller.abort();
  t.mock.timers.tick(5000); // serveRun's invocation-drop deadline has already elapsed.
  const result = await Promise.race([lease.drain(), Promise.resolve("still waiting")]);
  assert.deepEqual(result, { status: "timeout", pendingExecIds: [7] });
  await lease.release();
});
