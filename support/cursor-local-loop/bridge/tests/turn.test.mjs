// Focused HostTurn lifecycle-owner tests. Local execution uses the real
// runtime codecs and serveRun seam; no fake Node protocol adapter is involved.
import assert from "node:assert/strict";
import test from "node:test";
import { createRequire } from "node:module";
import protocol from "../protocol.cjs";
import run from "../run.cjs";
import switchesModule from "../switch.cjs";
import transportModule from "../transport.cjs";
import turn from "../turn.cjs";

const { createRunService } = run;
const { createSwitchService } = switchesModule;
const { createTransportApplication } = transportModule;
const { createTurnOwner } = turn;
const { protocolError } = protocol;
const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");

const LIFECYCLE = "66666666-6666-4666-8666-666666666666";
const contextBase = { lifecycleId: LIFECYCLE, sessionId: "session-1" };

function runMessage(text = "hello") {
  return new runtime.AgentClientMessage({
    message: {
      case: "runRequest",
      value: new runtime.AgentRunRequest({
        conversationId: "session-1",
        conversationState: new runtime.ConversationStateStructure({
          rootPromptMessagesJson: [Buffer.from(JSON.stringify({ role: "user", content: text }))],
        }),
        action: new runtime.ConversationAction({
          action: { case: "userMessageAction", value: { text } },
        }),
      }),
    },
  });
}

function runFrame(turnId, overrides = {}) {
  return {
    lifecycle_id: LIFECYCLE,
    correlation_id: 1,
    request_id: `request-${turnId}`,
    session_id: "session-1",
    turn_id: turnId,
    data_base64: Buffer.from(runMessage(turnId).toBinary()).toString("base64"),
    ...overrides,
  };
}

function collectingIo(frames) {
  return {
    send: async (type, fields) => {
      const frame = { protocol_version: 2, type, lifecycle_id: LIFECYCLE, ...fields };
      protocol.validateFrame(frame, { direction: "N2R" });
      frames.push({ type, fields });
    },
  };
}

function serverDelta(text) {
  return new runtime.AgentServerMessage({
    message: {
      case: "interactionUpdate",
      value: new runtime.InteractionUpdate({
        message: { case: "tokenDelta", value: { text } },
      }),
    },
  });
}

function delayed(ms = 5) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function minimalHost(overrides = {}) {
  const turns = new Map();
  const host = {
    async openSession({ prepare, context }) {
      return {
        lifecycleId: context.lifecycleId,
        sessionId: prepare.sessionId,
        store: { getConversationState: () => ({ toBinary: () => prepare.initialHistory }) },
      };
    },
    async closeSession() {},
    runTurn(input) {
      const record = {
        session: input.session,
        requestId: input.requestId,
        turnId: input.turnId,
        events: input.events,
        lease: null,
        drainResult: null,
        settlement: null,
      };
      turns.set(input.session.sessionId, record);
      return {
        events: input.events,
        settled: Promise.resolve(),
        setLease(lease) { record.lease = lease; },
        setDrainResult(result) { record.drainResult = result; },
        settle(settlement) { record.settlement = settlement; },
      };
    },
    subscribeExecEvents() {
      return { closed: false, async close() { this.closed = true; } };
    },
    async publishExecEvent() {},
    async acquireTurnLease(input) {
      return {
        resources: input.accessor,
        async cancel() {},
        async drain() { return { status: "drained", pendingExecIds: [] }; },
        async release() {},
      };
    },
    ...overrides,
  };
  return { host, turns };
}

function ownerService({ host, serveRun, runner = { run: async () => {} } }) {
  const owner = createTurnOwner({
    lifecycleId: LIFECYCLE,
    host,
    runnerFor: () => runner,
    maxQueueItems: 8,
    maxQueueBytes: 1024 * 1024,
  });
  const service = createRunService({
    serveRun,
    createContext: runtime.createContext,
    codecs: {
      AgentClientMessage: runtime.AgentClientMessage,
      AgentServerMessage: runtime.AgentServerMessage,
    },
    turns: owner,
  });
  return { owner, service };
}

function waitForCancel(observations = {}) {
  let started = Promise.withResolvers();
  const serveRun = async function* (_services, _requests, context) {
    observations.abortCount = observations.abortCount || 0;
    observations.started = true;
    yield serverDelta("partial");
    await new Promise((resolve) => {
      if (context.signal.aborted) {
        resolve();
        return;
      }
      context.signal.addEventListener("abort", () => {
        observations.abortCount += 1;
        resolve();
      }, { once: true });
    });
  };
  return { serveRun, started };
}

test("admission serializes per session, rejects duplicate active turn ids, and preserves the newer turn", async () => {
  const { host } = minimalHost();
  const gate = Promise.withResolvers();
  let calls = 0;
  const abortCounts = [];
  const serveRun = async function* (_services, _requests, context) {
    calls += 1;
    const call = calls;
    yield serverDelta(`partial-${call}`);
    if (call === 1) {
      await gate.promise;
    } else {
      await new Promise((resolve) => {
        if (context.signal.aborted) resolve();
        else context.signal.addEventListener("abort", resolve, { once: true });
      });
      abortCounts.push(call);
    }
  };
  const { service } = ownerService({ host, serveRun });
  const firstFrames = [];
  const secondFrames = [];
  try {
    const first = await service.startTurn(runFrame("turn-a"), collectingIo(firstFrames));
    assert.equal(first.admitted, true);
    const duplicateFrames = [];
    const duplicate = await service.startTurn(
      { ...runFrame("turn-a"), correlation_id: 9, request_id: "request-duplicate" },
      collectingIo(duplicateFrames),
    );
    assert.equal(duplicate.admitted, false, "a duplicate active turn id is rejected without disturbing the active turn");
    assert.equal(duplicateFrames[0].fields.status, "rejected");
    assert.equal(duplicateFrames[0].fields.error.code, "protocol-error");
    let secondResolved = false;
    const pendingSecond = service.startTurn(runFrame("turn-b"), collectingIo(secondFrames))
      .then((handle) => { secondResolved = true; return handle; });
    await delayed();
    assert.equal(secondResolved, false, "the next same-session turn waits for the previous settlement");
    gate.resolve();
    const second = await pendingSecond;
    const firstSettlement = await first.settled;
    assert.equal(firstSettlement.outcome, "cancelled");
    assert.equal(firstSettlement.reason, "superseded");
    assert.equal(firstFrames.at(-1).type, "turn_end");
    assert.equal(second.admitted, true);
    assert.equal(secondFrames[0].type, "turn_admission");
    assert.equal(secondFrames[0].fields.status, "accepted");
    await service.cancelRun({
      correlation_id: 21,
      request_id: "request-turn-b",
      turn_id: "turn-b",
      reason: { code: "user" },
    }, collectingIo(secondFrames));
    assert.equal((await second.settled).outcome, "cancelled");
    assert.deepEqual(abortCounts, [2]);
    assert.equal(secondFrames.filter((frame) => frame.type === "turn_end").length, 1);
  } finally {
    gate.resolve();
    await service.close();
  }
});

test("cancel acknowledgements are correlated, deduplicated, and non-terminal errors do not create extra terminals", async () => {
  const { host } = minimalHost();
  const observations = {};
  const { serveRun } = waitForCancel(observations);
  const { service } = ownerService({ host, serveRun });
  const frames = [];
  const io = collectingIo(frames);
  try {
    const handle = await service.startTurn(runFrame("turn-cancel"), io);
    await assert.rejects(
      service.cancelRun({
        correlation_id: 10,
        request_id: "wrong-request",
        turn_id: "turn-cancel",
        reason: { code: "user" },
      }, io),
      (error) => error.code === "stale-request",
    );
    const cancelFrame = {
      correlation_id: 11,
      request_id: "request-turn-cancel",
      turn_id: "turn-cancel",
      reason: { code: "user", message: "stop" },
    };
    await Promise.all([service.cancelRun(cancelFrame, io), service.cancelRun({ ...cancelFrame, correlation_id: 12 }, io)]);
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, "cancelled");
    assert.equal(observations.abortCount, 1, "one runtime cancellation is delivered for duplicate cancel requests");
    const acks = frames.filter((frame) => frame.type === "turn_cancel_ack");
    assert.deepEqual(acks.map((frame) => frame.fields.response_to), [11, 12]);
    assert.ok(acks.every((frame) => frame.fields.status === "accepted"));
    assert.equal(frames.filter((frame) => frame.type === "turn_end").length, 1);
    await service.cancelRun({ ...cancelFrame, correlation_id: 13 }, io);
    assert.equal(frames.at(-1).type, "turn_cancel_ack");
    assert.equal(frames.at(-1).fields.response_to, 13);
    assert.equal(frames.at(-1).fields.status, "already_settled");
    await service.cancelRun({
      correlation_id: 14,
      request_id: "request-missing",
      turn_id: "turn-missing",
      reason: { code: "user" },
    }, io);
    assert.equal(frames.at(-1).fields.status, "stale");
    assert.equal(frames.filter((frame) => frame.type === "turn_end").length, 1);
  } finally {
    await service.close();
  }
});

test("resource lease drains before the single terminal and a completed turn keeps completed outcome on drain timeout", async () => {
  const drain = Promise.withResolvers();
  const { host, turns } = minimalHost({
    async acquireTurnLease(input) {
      return {
        resources: input.accessor,
        async cancel() {},
        async drain() { return drain.promise; },
        async release() {},
      };
    },
  });
  const runner = { run: async () => {} };
  const serveRun = async function* (services, _requests, context) {
    yield serverDelta("before-drain");
    await services.agentClient.run(
      context,
      new runtime.ConversationStateStructure(),
      new runtime.ConversationAction({}),
      new runtime.ModelDetails(),
      null,
      { get: () => "accessor" },
      new runtime.InMemoryBlobStore(),
      new runtime.ControlledConversationActionManager(),
      { async handleCheckpoint() {} },
      [],
      {},
    );
  };
  const { service } = ownerService({ host, serveRun, runner });
  const frames = [];
  try {
    const handle = await service.startTurn(runFrame("turn-drain"), collectingIo(frames));
    await delayed();
    assert.ok(frames.some((frame) => frame.type === "server_message"));
    assert.equal(frames.some((frame) => frame.type === "turn_end"), false, "no terminal is written before drain settles");
    assert.equal(turns.get("session-1").lease !== null, true);
    drain.resolve({ status: "timeout", pendingExecIds: [9, 4, 9] });
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, "completed");
    assert.equal(settlement.reason, "completed");
    assert.deepEqual(settlement.drain, { status: "timeout", pending_exec_ids: [4, 9] });
    const terminal = frames.find((frame) => frame.type === "turn_end");
    assert.equal(terminal.fields.outcome, "completed");
    assert.deepEqual(terminal.fields.drain, { status: "timeout", pending_exec_ids: [4, 9] });
    assert.ok(frames.indexOf(terminal) > frames.findIndex((frame) => frame.type === "server_message"));
  } finally {
    drain.resolve({ status: "drained", pendingExecIds: [] });
    await service.close();
  }
});

test("forwarder write failure settles the turn as an error and still writes turn_end when possible", async () => {
  const { host } = minimalHost({
    runTurn(input) {
      const settled = new Promise((resolve) => {
        const cancel = () => resolve({
          status: "cancelled",
          requestId: input.requestId,
          turnId: input.turnId,
          error: { code: "request-cancelled", message: "turn cancelled", retry: "never" },
        });
        if (input.signal.aborted) cancel();
        else input.signal.addEventListener("abort", cancel, { once: true });
      });
      return {
        events: input.events,
        settled,
        setLease() {},
        setDrainResult() {},
        settle() {},
      };
    },
  });
  const serveRun = async function* (_services, _requests, context) {
    yield serverDelta("partial");
    await new Promise((resolve) => {
      if (context.signal.aborted) resolve();
      else context.signal.addEventListener("abort", resolve, { once: true });
    });
    throw Object.assign(new Error("runtime aborted"), { code: "canceled" });
  };
  const { service } = ownerService({ host, serveRun });
  const frames = [];
  const io = {
    send: async (type, fields) => {
      if (type === "server_message") {
        throw protocolError("protocol-error", "writer rejected server message");
      }
      protocol.validateFrame({ protocol_version: 2, type, lifecycle_id: LIFECYCLE, ...fields }, { direction: "N2R" });
      frames.push({ type, fields });
    },
  };
  try {
    const handle = await service.startTurn(runFrame("turn-forward-error"), io);
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, "error");
    assert.equal(settlement.error.code, "protocol-error");
    assert.equal(frames.at(-1).type, "turn_end");
    assert.equal(frames.at(-1).fields.outcome, "error");
  } finally {
    await service.close();
  }
});

test("beginClose rejects new admission before active turns drain", async () => {
  const { host } = minimalHost();
  const observations = {};
  const { serveRun } = waitForCancel(observations);
  const { service } = ownerService({ host, serveRun });
  const frames = [];
  try {
    const active = await service.startTurn(runFrame("turn-open"), collectingIo(frames));
    service.beginClose();
    const rejectedFrames = [];
    const rejected = await service.startTurn(
      { ...runFrame("turn-next"), correlation_id: 22 },
      collectingIo(rejectedFrames),
    );
    assert.equal(rejected.admitted, false);
    assert.equal(rejectedFrames[0].type, "turn_admission");
    assert.equal(rejectedFrames[0].fields.status, "rejected");
    assert.equal(rejectedFrames[0].fields.error.code, "shutdown-in-progress");
    await service.close();
    assert.equal((await active.settled).outcome, "cancelled");
    assert.equal(frames.filter((frame) => frame.type === "turn_end").length, 1);
  } finally {
    await service.close();
  }
});

test("close is idempotent, closes host sessions once, cancels races with one terminal, and late settlement stays identity-scoped", async () => {
  const storage = {
    async prepareSession(input) { return { ...input, status: "ready", error: null }; },
    async consumePreparedSessionStore(prepared) {
      return {
        ...prepared,
        store: {
          getConversationState: () => runtime.ConversationStateStructure.fromBinary(prepared.initialHistory),
        },
      };
    },
    async closeSession() {},
    async closeLifecycle() {},
  };
  const closes = [];
  const sessions = {
    async createHostedSession({ context, store }) {
      return { lifecycleId: context.lifecycleId, sessionId: context.sessionId, store };
    },
    async runTurn(input) { return { events: input.events, settled: Promise.resolve() }; },
    async cancelTurn(identity, reason) { return { status: "cancelled", requestId: identity.requestId, turnId: identity.turnId, error: { code: "request-cancelled", message: reason.message, retry: "never" } }; },
    async closeSession(session) { closes.push(session.sessionId); },
    async closeLifecycle() { closes.push("lifecycle"); },
    get() { return null; },
    lastEventId() { return null; },
  };
  const observations = {};
  const { serveRun } = waitForCancel(observations);
  const owner = createTurnOwner({
    lifecycleId: LIFECYCLE,
    sessions,
    storage,
    runnerFor: () => ({ run: async () => {} }),
  });
  const service = createRunService({
    serveRun,
    createContext: runtime.createContext,
    codecs: { AgentClientMessage: runtime.AgentClientMessage, AgentServerMessage: runtime.AgentServerMessage },
    turns: owner,
  });
  const frames = [];
  try {
    const first = await service.startTurn(runFrame("turn-one"), collectingIo(frames));
    await service.cancelRun({
      correlation_id: 19,
      request_id: "request-turn-one",
      turn_id: "turn-one",
      reason: { code: "user" },
    }, collectingIo(frames));
    assert.equal((await first.settled).outcome, "cancelled");
    const late = await service.cancelRun({
      correlation_id: 20,
      request_id: "request-turn-one",
      turn_id: "turn-one",
      reason: { code: "user" },
    }, collectingIo(frames));
    assert.equal(frames.at(-1).type, "turn_cancel_ack");
    assert.equal(frames.at(-1).fields.status, "already_settled");
    assert.equal(late, undefined);

    const session = owner.get("session-1");
    assert.ok(session);
    const closeReason = { code: "lifecycle-ended", message: "done" };
    await Promise.all([owner.closeSession(session, closeReason), owner.closeSession(session, closeReason)]);
    assert.deepEqual(closes, ["session-1"], "concurrent session close runs once");
    const race = await service.startTurn(runFrame("turn-race"), collectingIo(frames));
    const reopened = owner.get("session-1");
    assert.notEqual(reopened, session, "the next turn reopens the closed session with a new identity");
    await Promise.all([service.close(), owner.closeLifecycle(), owner.closeLifecycle()]);
    assert.equal((await race.settled).outcome, "cancelled");
    assert.equal(closes.filter((entry) => entry === "session-1").length, 2);
    assert.equal(closes.filter((entry) => entry === "lifecycle").length, 1, "closeLifecycle runs once for concurrent callers");
    const afterClose = await service.startTurn(runFrame("turn-after-close"), collectingIo([]));
    assert.equal(afterClose.admitted, false, "admission after close is rejected");
    assert.equal(frames.filter((frame) => frame.type === "turn_end").length, 2);
  } finally {
    await owner.closeLifecycle().catch(() => {});
  }
});

test("real resource drain timeout keeps a completed terminal and reports the drain result", async () => {
  const storage = {
    async prepareSession(input) { return { ...input, status: "ready", error: null }; },
    async consumePreparedSessionStore(prepared) {
      return {
        ...prepared,
        store: {
          getConversationState: () => runtime.ConversationStateStructure.fromBinary(prepared.initialHistory),
        },
      };
    },
    async closeSession() {},
    async closeLifecycle() {},
  };
  const sessions = {
    async createHostedSession({ context, store }) {
      return { lifecycleId: context.lifecycleId, sessionId: context.sessionId, store };
    },
    async runTurn(input) {
      return {
        events: input.events,
        settled: Promise.resolve({ status: "completed", requestId: input.requestId, turnId: input.turnId, usage: null, error: null }),
      };
    },
    async cancelTurn(identity, reason) {
      return { status: "cancelled", requestId: identity.requestId, turnId: identity.turnId, usage: null, error: { code: "request-cancelled", message: reason.message, retry: "never" } };
    },
    async closeSession() {},
    async closeLifecycle() {},
    get() { return null; },
    lastEventId() { return null; },
  };
  const pendingExec = new runtime.AgentServerMessage({
    message: { case: "execServerMessage", value: new runtime.ExecServerMessage({ id: 42 }) },
  });
  const serveRun = async function* (services, _requests, context) {
    yield pendingExec;
    await services.agentClient.run(
      context,
      new runtime.ConversationStateStructure(),
      new runtime.ConversationAction({}),
      new runtime.ModelDetails(),
      null,
      { get: () => "resource" },
      new runtime.InMemoryBlobStore(),
      new runtime.ControlledConversationActionManager(),
      { async handleCheckpoint() {} },
      [],
      {},
    );
    yield serverDelta("complete");
  };
  const owner = createTurnOwner({
    lifecycleId: LIFECYCLE,
    runtime,
    sessions,
    storage,
    runnerFor: () => ({ run: async () => {} }),
    resourceDrainTimeoutMs: 25,
  });
  const service = createRunService({
    serveRun,
    createContext: runtime.createContext,
    codecs: { AgentClientMessage: runtime.AgentClientMessage, AgentServerMessage: runtime.AgentServerMessage },
    turns: owner,
  });
  const frames = [];
  try {
    const handle = await service.startTurn(runFrame("turn-real-drain"), collectingIo(frames));
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, "completed");
    assert.equal(settlement.reason, "completed");
    assert.deepEqual(settlement.drain, { status: "timeout", pending_exec_ids: [42] });
    const terminal = frames.find((frame) => frame.type === "turn_end");
    assert.equal(terminal.fields.outcome, "completed");
    assert.deepEqual(terminal.fields.drain, { status: "timeout", pending_exec_ids: [42] });
    assert.equal(terminal.fields.error, null);
    assert.ok(frames.findIndex((frame) => frame.type === "server_message") < frames.indexOf(terminal));
  } finally {
    await service.close();
  }
});

test("close summaries reflect settlement and drain at acknowledgement time", async () => {
  const drainGate = Promise.withResolvers();
  const { host } = minimalHost({
    async acquireTurnLease(input) {
      return {
        resources: input.accessor,
        async cancel() {},
        async drain() { return drainGate.promise; },
        async release() {},
      };
    },
  });
  const serveRun = async function* (services, _requests, context) {
    yield serverDelta("before-close");
    context.signal.addEventListener(
      "abort",
      () => drainGate.resolve({ status: "timeout", pendingExecIds: [5] }),
      { once: true },
    );
    await services.agentClient.run(
      context,
      new runtime.ConversationStateStructure(),
      new runtime.ConversationAction({}),
      new runtime.ModelDetails(),
      null,
      { get: () => "accessor" },
      new runtime.InMemoryBlobStore(),
      new runtime.ControlledConversationActionManager(),
      { async handleCheckpoint() {} },
      [],
      {},
    );
  };
  const { service } = ownerService({ host, serveRun });
  const frames = [];
  try {
    await service.startTurn(runFrame("turn-close-summary"), collectingIo(frames));
    await delayed();
    const summary = service.activeTurnSummary();
    assert.equal(summary.length, 1);
    assert.equal(summary[0].settlement, "unsettled");
    service.beginClose();
    const result = await service.close({ code: "shutdown", message: "closing" });
    assert.equal(summary[0].settlement, "settled", "the snapshot getter reads the final settlement");
    assert.equal(summary[0].drain_status, "timeout");
    assert.equal(result.turns.length, 1);
    assert.equal(result.turns[0].settlement, "settled");
    assert.equal(result.turns[0].drain_status, "timeout");
    const terminal = frames.find((frame) => frame.type === "turn_end");
    assert.equal(terminal.fields.outcome, "cancelled");
    assert.equal(terminal.fields.reason, "shutdown");
    assert.deepEqual(terminal.fields.drain, { status: "timeout", pending_exec_ids: [5] });
  } finally {
    drainGate.resolve({ status: "drained", pendingExecIds: [] });
    await service.close();
  }
});

test("a distinct host event stream falls back to the turn event queue with monotonic ids", async () => {
  const hostMessage = serverDelta("from-host");
  const { host } = minimalHost({
    runTurn(input) {
      return {
        events: (async function* () {
          yield {
            type: "server_message",
            requestId: input.requestId,
            turnId: input.turnId,
            eventId: "1",
            data: Buffer.from(hostMessage.toBinary()),
          };
        })(),
        settled: Promise.resolve({
          status: "completed",
          requestId: input.requestId,
          turnId: input.turnId,
          usage: null,
          error: null,
        }),
        setLease() {},
        setDrainResult() {},
        settle() {},
      };
    },
  });
  const serveRun = async function* () {
    yield serverDelta("fallback");
  };
  const { service } = ownerService({ host, serveRun });
  const frames = [];
  try {
    const handle = await service.startTurn(runFrame("turn-fallback"), collectingIo(frames));
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, "completed");
    assert.deepEqual(frames.map((frame) => frame.type), [
      "turn_admission",
      "server_message",
      "server_message",
      "turn_end",
    ]);
    const ids = frames
      .filter((frame) => frame.type !== "turn_admission")
      .map((frame) => frame.fields.event_id);
    assert.equal(ids.length, 3);
    for (let index = 1; index < ids.length; index += 1) {
      assert.ok(BigInt(ids[index]) > BigInt(ids[index - 1]), `non-monotonic event ids: ${ids}`);
    }
  } finally {
    await service.close();
  }
});

test("cancelTurn cancels a local turn while its hosted session is still opening", async () => {
  const gate = Promise.withResolvers();
  const { host } = minimalHost();
  const defaultOpen = host.openSession;
  host.openSession = async (input) => {
    await gate.promise;
    return defaultOpen(input);
  };
  const observations = {};
  const { serveRun } = waitForCancel(observations);
  const { service, owner } = ownerService({ host, serveRun });
  const frames = [];
  try {
    const starting = service.startTurn(runFrame("turn-opening"), collectingIo(frames));
    await delayed();
    const cancelling = owner.cancelTurn(
      { lifecycleId: LIFECYCLE, sessionId: "session-1", requestId: "request-turn-opening", turnId: "turn-opening" },
      { code: "user", message: "cancel before session" },
    );
    gate.resolve();
    const handle = await starting;
    const settlement = await cancelling;
    assert.equal(settlement.outcome, "cancelled");
    assert.equal((await handle.settled).outcome, "cancelled");
    assert.equal(frames.filter((frame) => frame.type === "turn_end").length, 1);
  } finally {
    gate.resolve();
    await owner.closeLifecycle().catch(() => {});
  }
});

test("closeLifecycle cancels active local turns before host cleanup", async () => {
  const { host } = minimalHost();
  const observations = {};
  const { serveRun } = waitForCancel(observations);
  const { service, owner } = ownerService({ host, serveRun });
  const frames = [];
  try {
    const handle = await service.startTurn(runFrame("turn-lifecycle-close"), collectingIo(frames));
    await delayed();
    await owner.closeLifecycle();
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, "cancelled");
    assert.equal(frames.filter((frame) => frame.type === "turn_end").length, 1);
    assert.equal(owner.isClosing(), true);
  } finally {
    await owner.closeLifecycle().catch(() => {});
  }
});

test("adopted sessions continue without reopening and mismatches close before reopening", async () => {
  const frameContext = {
    model_selection: { kind: "local", id: "m", parameters: {} },
    model_config_fingerprint: "a".repeat(64),
    conversation_identity: { subagent_kind: null, parent_conversation_id: null, parent_tool_call_id: null },
    workspace_override: null,
  };
  const decodedState = (frame) =>
    runtime.AgentClientMessage.fromBinary(Buffer.from(frame.data_base64, "base64")).message.value.conversationState;
  const adoptedContext = (sessionId) => ({
    lifecycleId: LIFECYCLE,
    sessionId,
    modelSelection: frameContext.model_selection,
    modelConfigFingerprint: frameContext.model_config_fingerprint,
    conversationIdentity: {
      subagentKind: null,
      parentConversationId: null,
      parentToolCallId: null,
      rootConversationId: null,
    },
    workspaceOverride: null,
  });
  const firstFrame = { ...runFrame("turn-adopt"), ...frameContext };
  const secondFrame = { ...runFrame("turn-adopt-mismatch"), ...frameContext, session_id: "session-2", request_id: "request-turn-adopt-mismatch" };
  const adoptedOne = {
    lifecycleId: LIFECYCLE,
    sessionId: "session-1",
    context: adoptedContext("session-1"),
    store: { getConversationState: () => decodedState(firstFrame) },
    closed: false,
  };
  const adoptedTwo = {
    lifecycleId: LIFECYCLE,
    sessionId: "session-2",
    context: adoptedContext("session-2"),
    store: { getConversationState: () => runtime.ConversationStateStructure.fromBinary(decodedState(firstFrame).toBinary()) },
    closed: false,
  };
  const opened = [];
  const closed = [];
  const runSessions = [];
  const { host } = minimalHost({ async closeSession(session) { closed.push(session); } });
  const defaultOpen = host.openSession;
  const defaultRun = host.runTurn;
  host.openSession = async (input) => {
    opened.push(input);
    return defaultOpen(input);
  };
  host.runTurn = (input) => {
    runSessions.push(input.session);
    return defaultRun(input);
  };
  const owner = createTurnOwner({
    lifecycleId: LIFECYCLE,
    host,
    runnerFor: () => ({ run: async () => {} }),
  });
  owner.adoptSession(adoptedOne);
  owner.adoptSession(adoptedTwo);
  const service = createRunService({
    serveRun: async function* () {},
    createContext: runtime.createContext,
    codecs: { AgentClientMessage: runtime.AgentClientMessage, AgentServerMessage: runtime.AgentServerMessage },
    turns: owner,
  });
  try {
    const first = await service.startTurn(firstFrame, collectingIo([]));
    assert.equal((await first.settled).outcome, "completed");
    assert.equal(opened.length, 0, "a matching adopted session is not reopened");
    assert.equal(closed.length, 0);
    assert.equal(runSessions[0], adoptedOne);

    const second = await service.startTurn(secondFrame, collectingIo([]));
    assert.equal((await second.settled).outcome, "completed");
    assert.deepEqual(closed, [adoptedTwo], "a mismatched adopted session is closed before replacement");
    assert.equal(opened.length, 1);
    assert.notEqual(runSessions[1], adoptedTwo);
  } finally {
    await owner.closeLifecycle().catch(() => {});
  }
});

function switchOwnerFixture({ drain = { status: "drained", pendingExecIds: [] }, advance = true, cancelError = null } = {}) {
  let eventId = "5";
  const calls = [];
  const deferred = Promise.withResolvers();
  const sessions = {
    createHostedSession: async ({ context }) => ({
      lifecycleId: context.lifecycleId,
      sessionId: context.sessionId,
      closed: false,
    }),
    runTurn: async (input) => ({ events: input.events, settled: deferred.promise }),
    cancelTurn: async (identity) => ({
      status: "cancelled",
      requestId: identity.requestId,
      turnId: identity.turnId,
      usage: null,
      error: { code: "request-cancelled", message: "cancelled", retry: "never" },
    }),
    closeSession: async () => {},
    closeLifecycle: async () => {},
    lastEventId: () => eventId,
    cancelForModelSwitch: async (sessionId, turnId, switchId) => {
      calls.push({ kind: "cancel", sessionId, turnId, switchId });
      if (cancelError) throw cancelError;
      if (advance) eventId = String(BigInt(eventId) + 1n);
      deferred.resolve({
        status: "cancelled",
        requestId: "request-old",
        turnId,
        usage: null,
        error: { code: "request-cancelled", message: "cancelled", retry: "never" },
      });
      return { status: "cancelled" };
    },
  };
  const storage = {
    prepareSession: async (prepare) => ({ sessionId: prepare.sessionId, status: "ready", error: null }),
    consumePreparedSessionStore: async (prepared) => ({ sessionId: prepared.sessionId }),
    closeSession: async () => {},
  };
  const owner = createTurnOwner({ lifecycleId: LIFECYCLE, sessions, storage });
  return { owner, sessions, storage, calls, deferred, getEventId: () => eventId };
}

async function directSwitchTurn(fixture, { drain, onModelSwitchCancel } = {}) {
  const context = { lifecycleId: LIFECYCLE, sessionId: "session-switch" };
  const session = await fixture.owner.openSession({
    prepare: { sessionId: "session-switch", initialHistory: new Uint8Array() },
    context,
  });
  const turn = await fixture.owner.runTurn({
    session,
    context,
    requestId: "request-old",
    turnId: "turn-old",
    rawRunRequest: new Uint8Array(),
    signal: new AbortController().signal,
    events: (async function* () {})(),
    onModelSwitchCancel,
  });
  turn.setDrainResult(drain);
  return { session, turn };
}

function switchSourceFrame(overrides = {}) {
  return {
    switch_id: "sw",
    switch_revision: 2,
    request_id: "request-old",
    turn_id: "turn-old",
    reason: { code: "model-switch", message: "switch" },
    ...overrides,
  };
}

test("finishModelSwitchSource marks the source before cancel and verifies the drained checkpoint advance", async () => {
  const fixture = switchOwnerFixture();
  const originalCancel = fixture.sessions.cancelForModelSwitch;
  const order = [];
  fixture.sessions.cancelForModelSwitch = async (...args) => {
    order.push("cancel");
    return originalCancel(...args);
  };
  const { session } = await directSwitchTurn(fixture, {
    drain: { status: "drained", pendingExecIds: [] },
    onModelSwitchCancel: () => order.push("mark"),
  });
  const result = await fixture.owner.finishModelSwitchSource(switchSourceFrame());
  assert.equal(result.session, session);
  assert.deepEqual(order, ["mark", "cancel"]);
  assert.deepEqual(fixture.calls[0], {
    kind: "cancel",
    sessionId: "session-switch",
    turnId: "turn-old",
    switchId: "sw",
  });
  assert.equal(fixture.getEventId(), "6");
});

test("finishModelSwitchSource rejects timeout, disconnected, pending, and unadvanced checkpoints", async () => {
  for (const [drain, code] of [
    [{ status: "timeout", pendingExecIds: [4] }, "exec-drain-timeout"],
    [{ status: "disconnected", pendingExecIds: [4] }, "client-disconnected"],
    [{ status: "drained", pendingExecIds: [4] }, "exec-drain-timeout"],
    [null, "exec-drain-timeout"],
  ]) {
    const fixture = switchOwnerFixture();
    await directSwitchTurn(fixture, { drain });
    await assert.rejects(
      fixture.owner.finishModelSwitchSource(switchSourceFrame()),
      (error) => error.code === code,
    );
  }
  const stalled = switchOwnerFixture({ advance: false });
  await directSwitchTurn(stalled, { drain: { status: "drained", pendingExecIds: [] } });
  await assert.rejects(
    stalled.owner.finishModelSwitchSource(switchSourceFrame()),
    (error) => error.code === "switch-retry-required",
  );
});

test("finishModelSwitchSource propagates cancel failure without settling the source", async () => {
  const cancelError = Object.assign(new Error("cancel failed"), { code: "request-cancelled" });
  const fixture = switchOwnerFixture({ cancelError });
  const { turn } = await directSwitchTurn(fixture, {
    drain: { status: "drained", pendingExecIds: [] },
    onModelSwitchCancel: () => {},
  });
  await assert.rejects(
    fixture.owner.finishModelSwitchSource(switchSourceFrame()),
    (error) => error.code === "request-cancelled",
  );
  assert.equal(fixture.owner.activeTurn("session-switch")?.turnId, "turn-old");
  assert.equal(fixture.calls.length, 1);
  turn.setDrainResult({ status: "drained", pendingExecIds: [] });
});

async function localSwitchHarness({ cancelMode = "advance" } = {}) {
  let owner = null;
  let eventId = "1";
  let snapshot = null;
  let markObserved = null;
  const frames = [];
  const cancelCalls = [];
  const hosted = Promise.withResolvers();
  const releaseServeRun = Promise.withResolvers();
  const partialSent = Promise.withResolvers();
  const io = {
    send: async (type, fields) => {
      protocol.validateFrame(
        { protocol_version: 2, type, lifecycle_id: LIFECYCLE, ...fields },
        { direction: "N2R" },
      );
      frames.push({ type, fields });
      if (type === "server_message") partialSent.resolve();
    },
  };
  const sessions = {
    createHostedSession: async ({ context }) => ({
      lifecycleId: context.lifecycleId,
      sessionId: context.sessionId,
      closed: false,
    }),
    runTurn: async (input) => ({ events: input.events, settled: hosted.promise }),
    cancelTurn: async (identity) => ({
      status: "cancelled",
      requestId: identity.requestId,
      turnId: identity.turnId,
      usage: null,
      error: { code: "request-cancelled", message: "cancelled", retry: "never" },
    }),
    closeSession: async () => {},
    closeLifecycle: async () => {},
    lastEventId: () => eventId,
    cancelForModelSwitch: async (sessionId, turnId, switchId) => {
      const active = owner.activeTurn("session-1");
      markObserved = Boolean(active?.modelSwitchCancelled) && active?.cancelReason === "model-switch";
      cancelCalls.push({ sessionId, turnId, switchId });
      if (cancelMode === "fail" && cancelCalls.length === 1) {
        throw Object.assign(new Error("cancel failed"), { code: "request-cancelled" });
      }
      eventId = String(BigInt(eventId) + 1n);
      hosted.resolve({
        status: "cancelled",
        requestId: "request-turn-switch",
        turnId,
        usage: null,
        error: { code: "request-cancelled", message: "cancelled", retry: "never" },
      });
      releaseServeRun.resolve();
      return { status: "cancelled" };
    },
  };
  const storage = {
    prepareSession: async (prepare) => ({ sessionId: prepare.sessionId, status: "ready", error: null }),
    consumePreparedSessionStore: async (prepared) => ({ sessionId: prepared.sessionId }),
    exportLatestCheckpoint: async (sessionId, options) => {
      snapshot = { sessionId, options, frameTypes: frames.map((frame) => frame.type) };
      return { sessionId, history: Buffer.from("history"), blobs: [], lastEventId: options.lastEventId };
    },
    closeSession: async () => {},
    closeLifecycle: async () => {},
  };
  owner = createTurnOwner({
    lifecycleId: LIFECYCLE,
    sessions,
    storage,
    runnerFor: () => ({ run: async () => {} }),
  });
  const serveRun = async function* (services, _requests, context) {
    const running = services.agentClient.run(...leaseArgs(services, context));
    await running;
    yield serverDelta("partial");
    await releaseServeRun.promise;
  };
  const service = createRunService({
    serveRun,
    createContext: runtime.createContext,
    codecs: { AgentClientMessage: runtime.AgentClientMessage, AgentServerMessage: runtime.AgentServerMessage },
    turns: owner,
  });
  const switches = createSwitchService({ turns: owner, storage, runtime });
  const transport = createTransportApplication({ turns: owner, barrier: switches, switches });
  return {
    owner,
    service,
    transport,
    io,
    frames,
    cancelCalls,
    waitPartial: () => partialSent.promise,
    getEventId: () => eventId,
    getSnapshot: () => snapshot,
    markObserved: () => markObserved,
  };
}

test("model switch settles the source turn_end before checkpoint export and switch result", async () => {
  const harness = await localSwitchHarness();
  try {
    const handle = await harness.service.startTurn(runFrame("turn-switch"), harness.io);
    await harness.waitPartial();
    const frame = {
      lifecycle_id: LIFECYCLE,
      correlation_id: 9,
      switch_id: "sw",
      switch_revision: 2,
      request_id: "request-turn-switch",
      turn_id: "turn-switch",
      reason: { code: "model-switch", message: "switch" },
    };
    await harness.transport.finishModelSwitch(frame, harness.io);
    const types = harness.frames.map((entry) => entry.type);
    assert.equal(types.filter((type) => type === "turn_end").length, 1);
    const endIndex = types.indexOf("turn_end");
    const resultIndex = types.indexOf("switch_model_result");
    assert.ok(endIndex >= 0 && resultIndex > endIndex, JSON.stringify(types));
    const snapshot = harness.getSnapshot();
    assert.ok(snapshot.frameTypes.includes("turn_end"), "checkpoint export happens after the source terminal");
    assert.equal(snapshot.options.lastEventId, "2");
    assert.equal(harness.markObserved(), true);
    assert.deepEqual(harness.cancelCalls, [{
      sessionId: "session-1",
      turnId: "turn-switch",
      switchId: "sw",
    }]);
    const result = harness.frames[resultIndex];
    assert.equal(result.fields.status, "equal");
    assert.equal(result.fields.session_id, "session-1");
    assert.equal(result.fields.error, null);
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, "cancelled");
    assert.equal(settlement.reason, "model-switch");
    assert.deepEqual(settlement.drain, { status: "drained", pending_exec_ids: [] });
    await assert.rejects(
      harness.owner.finishModelSwitchSource({ ...frame, reason: { code: "model-switch", message: "switch" } }),
      (error) => error.code === "stale-request",
    );
    assert.equal(harness.frames.filter((entry) => entry.type === "turn_end").length, 1);
  } finally {
    await harness.owner.closeLifecycle().catch(() => {});
  }
});

test("finishModelSwitchSource rolls back a failed source cancel and retries once on the active turn", async () => {
  const harness = await localSwitchHarness({ cancelMode: "fail" });
  try {
    const handle = await harness.service.startTurn(runFrame("turn-switch"), harness.io);
    await harness.waitPartial();
    const frame = {
      switch_id: "sw",
      switch_revision: 2,
      request_id: "request-turn-switch",
      turn_id: "turn-switch",
      reason: { code: "model-switch", message: "switch" },
    };
    await assert.rejects(
      harness.owner.finishModelSwitchSource(frame),
      (error) => error.code === "request-cancelled",
    );
    const active = harness.owner.activeTurn("session-1");
    assert.ok(active);
    assert.equal(active.cancelRequested, false);
    assert.equal(active.cancelReason, null);
    assert.equal(active.modelSwitchCancelled, false);
    assert.equal(harness.frames.some((entry) => entry.type === "turn_end"), false);
    const result = await harness.owner.finishModelSwitchSource(frame);
    assert.equal(result.session.sessionId, "session-1");
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, "cancelled");
    assert.equal(settlement.reason, "model-switch");
    assert.equal(harness.cancelCalls.length, 2);
    assert.equal(harness.frames.filter((entry) => entry.type === "turn_end").length, 1);
  } finally {
    await harness.owner.closeLifecycle().catch(() => {});
  }
});

test("adopted sessions close once through the turn owner and stop being adopted", async () => {
  const closedSessions = [];
  const closedStorage = [];
  const sessions = {
    createHostedSession: async ({ context }) => ({
      lifecycleId: context.lifecycleId,
      sessionId: context.sessionId,
      closed: false,
    }),
    runTurn: async () => ({ events: (async function* () {})(), settled: Promise.resolve() }),
    cancelTurn: async () => ({ status: "cancelled" }),
    closeSession: async (session) => closedSessions.push(session.sessionId),
    closeLifecycle: async () => {},
  };
  const storage = {
    prepareSession: async (prepare) => ({ sessionId: prepare.sessionId, status: "ready", error: null }),
    consumePreparedSessionStore: async (prepared) => ({ sessionId: prepared.sessionId }),
    closeSession: async (sessionId) => closedStorage.push(sessionId),
    closeLifecycle: async () => {},
  };
  const owner = createTurnOwner({ lifecycleId: LIFECYCLE, sessions, storage });
  const context = { lifecycleId: LIFECYCLE, sessionId: "session-adopt" };
  const prepare = () => ({
    prepare: { sessionId: "session-adopt", initialHistory: new Uint8Array() },
    context,
  });
  const first = await owner.openSession(prepare());
  owner.adoptSession(first);
  await owner.closeAdoptedSession("session-adopt", { code: "shutdown", message: "discard" });
  assert.deepEqual(closedSessions, ["session-adopt"]);
  assert.deepEqual(closedStorage, ["session-adopt"]);
  await owner.closeAdoptedSession("session-adopt", { code: "shutdown", message: "discard again" });
  await owner.closeSession(first);
  assert.deepEqual(closedSessions, ["session-adopt"], "an already closed adopted session is not closed twice");
  assert.deepEqual(closedStorage, ["session-adopt"]);

  const second = await owner.openSession(prepare());
  owner.adoptSession(second);
  await owner.closeSession(second, { code: "shutdown", message: "closing adopted" });
  await owner.closeAdoptedSession("session-adopt", { code: "shutdown", message: "after close" });
  assert.deepEqual(closedSessions, ["session-adopt", "session-adopt"]);
  assert.deepEqual(closedStorage, ["session-adopt", "session-adopt"]);
  await owner.closeLifecycle();
});

function cancellationServeRun(started, stop) {
  return async function* (services, requests, context) {
    started.resolve();
    yield serverDelta("partial");
    (async () => {
      for (;;) {
        const message = await requests.shift();
        if (
          message === null ||
          (message?.message?.case === "conversationAction" &&
            message.message.value.action?.case === "cancelAction")
        ) {
          stop.resolve();
          return;
        }
      }
    })();
    await services.agentClient.run(...leaseArgs(services, context));
  };
}

function leaseArgs(services, context) {
  return [
    context,
    new runtime.ConversationStateStructure(),
    new runtime.ConversationAction({}),
    new runtime.ModelDetails(),
    null,
    { get: () => "accessor" },
    new runtime.InMemoryBlobStore(),
    new runtime.ControlledConversationActionManager(),
    { async handleCheckpoint() {} },
    [],
    {},
  ];
}

test("local settlement classification keeps the fixed outcome, reason, and retry taxonomy", async () => {
  const cases = [
    {
      name: "completed",
      outcome: "completed",
      reason: "completed",
      code: null,
      retry: null,
    },
    {
      name: "provider",
      error: protocolError("unavailable", "provider error: upstream", { retry: "new-request" }),
      outcome: "error",
      reason: "provider-failure",
      code: "unavailable",
      retry: "new-request",
    },
    {
      name: "protocol",
      error: protocolError("protocol-error", "malformed frame", { retry: "never" }),
      outcome: "error",
      reason: "protocol-failure",
      code: "protocol-error",
      retry: "never",
    },
    {
      name: "internal",
      error: protocolError("internal", "unexpected local state", { retry: "never" }),
      outcome: "error",
      reason: "internal-error",
      code: "internal",
      retry: "never",
    },
  ];
  for (const entry of cases) {
    const { host } = minimalHost();
    const runner = {
      async run() {
        if (entry.error) throw entry.error;
      },
    };
    const serveRun = async function* (services, _requests, context) {
      await services.agentClient.run(...leaseArgs(services, context));
    };
    const { service } = ownerService({ host, serveRun, runner });
    const frames = [];
    const handle = await service.startTurn(runFrame(`turn-taxonomy-${entry.name}`), collectingIo(frames));
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, entry.outcome, entry.name);
    assert.equal(settlement.reason, entry.reason, entry.name);
    assert.deepEqual(settlement.drain, { status: "drained", pending_exec_ids: [] }, entry.name);
    assert.equal(settlement.error?.code ?? null, entry.code, entry.name);
    assert.equal(settlement.error?.retry ?? null, entry.retry, entry.name);
    assert.ok(
      ["never", "new-request", "explicit-model"].includes(settlement.error?.retry ?? "never"),
      entry.name,
    );
    const terminals = frames.filter((frame) => frame.type === "turn_end");
    assert.equal(terminals.length, 1, entry.name);
    assert.equal(terminals[0].fields.outcome, entry.outcome, entry.name);
    assert.equal(terminals[0].fields.reason, entry.reason, entry.name);
  }
});

test("every run-cancel reason settles once as cancelled with its v2 reason", async () => {
  const cases = [
    ["user", "request-cancelled"],
    ["shutdown", "request-cancelled"],
    ["lifecycle-ended", "request-cancelled"],
    ["timeout", "request-cancelled"],
    ["client-disconnected", "client-disconnected"],
  ];
  for (const [code, errorCode] of cases) {
    const { host } = minimalHost();
    const started = Promise.withResolvers();
    const stop = Promise.withResolvers();
    const runner = {
      async run(args) {
        await Promise.race([
          new Promise((resolve) => {
            if (args.ctx.signal.aborted) resolve();
            else args.ctx.signal.addEventListener("abort", resolve, { once: true });
          }),
          stop.promise,
        ]);
      },
    };
    const { service } = ownerService({
      host,
      runner,
      serveRun: cancellationServeRun(started, stop),
    });
    const frames = [];
    const io = collectingIo(frames);
    try {
      const handle = await service.startTurn(runFrame(`turn-reason-${code}`), io);
      await started.promise;
      await service.cancelRun({
        correlation_id: 21,
        request_id: `request-turn-reason-${code}`,
        turn_id: `turn-reason-${code}`,
        reason: { code, message: `cancel ${code}` },
      }, io);
      const settlement = await handle.settled;
      assert.equal(settlement.outcome, "cancelled", code);
      assert.equal(settlement.reason, code, code);
      assert.equal(settlement.error.code, errorCode, code);
      assert.equal(settlement.error.retry, "never", code);
      assert.deepEqual(settlement.drain, { status: "drained", pending_exec_ids: [] }, code);
      const terminals = frames.filter((frame) => frame.type === "turn_end");
      assert.equal(terminals.length, 1, code);
      assert.equal(terminals[0].fields.reason, code, code);
      const acks = frames.filter((frame) => frame.type === "turn_cancel_ack");
      assert.ok(acks.some((frame) => frame.fields.status === "accepted"), code);
    } finally {
      await service.close();
    }
  }
});

test("child continuation keeps background work while explicit stop still cascades", async () => {
  const cancellations = [];
  const { host } = minimalHost({
    cancelBackgroundWork: async (sessionId) => {
      cancellations.push(sessionId);
    },
  });
  const observations = {};
  const { serveRun } = waitForCancel(observations);
  const { service } = ownerService({ host, serveRun });
  const frames = [];
  const io = collectingIo(frames);
  const childIdentity = {
    subagent_kind: "generalPurpose",
    parent_conversation_id: "root-session",
    parent_tool_call_id: "call-child",
    root_conversation_id: "root-session",
  };
  const message = runMessage("continue child");
  const frame = (turnId, correlationId) => ({
    lifecycle_id: LIFECYCLE,
    correlation_id: correlationId,
    request_id: `request-${turnId}`,
    session_id: "child-session",
    turn_id: turnId,
    data_base64: Buffer.from(message.toBinary()).toString("base64"),
    conversation_identity: childIdentity,
  });
  try {
    const first = await service.startTurn(frame("child-before", 31), io);
    await delayed();
    const second = await service.startTurn(frame("child-after", 32), io);
    assert.equal((await first.settled).outcome, "cancelled");
    assert.equal((await first.settled).reason, "superseded");
    assert.deepEqual(cancellations, [], "a continuation must keep the child's background shells");
    await service.cancelRun({
      correlation_id: 33,
      request_id: "request-child-after",
      turn_id: "child-after",
      reason: { code: "user" },
    }, io);
    assert.equal((await second.settled).outcome, "cancelled");
    assert.deepEqual(cancellations, ["child-session"], "explicit user stop still cascades background work");
  } finally {
    await service.close();
  }
});

test("client cancel resolutions reach serveRun after a racing user cancel frame without duplicate ack or terminal", async () => {
  const { host } = minimalHost();
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const resolutionsSeen = [];
  const serveRun = async function* (_services, requests, context) {
    let aborted = false;
    const abort = new Promise((resolve) => {
      if (context.signal.aborted) {
        aborted = true;
        resolve();
        return;
      }
      context.signal.addEventListener("abort", () => {
        aborted = true;
        resolve();
      }, { once: true });
    });
    started.resolve();
    await Promise.race([release.promise, abort]);
    if (aborted) return;
    for await (const message of requests) {
      if (
        message.message.case === "conversationAction" &&
        message.message.value.action?.case === "cancelAction"
      ) {
        const resolutions = message.message.value.action.value.interruptedPendingToolCallResolutions;
        resolutionsSeen.push(resolutions?.resolutions.map((entry) => entry.toolCallId) ?? []);
        return;
      }
    }
  };
  const { service } = ownerService({ host, serveRun });
  const frames = [];
  const io = collectingIo(frames);
  const cancelMessage = new runtime.AgentClientMessage({
    message: {
      case: "conversationAction",
      value: new runtime.ConversationAction({
        action: {
          case: "cancelAction",
          value: {
            reason: "user",
            interruptedPendingToolCallResolutions: {
              resolutions: [{
                toolCallId: "tool-1",
                resolution: { case: "taskResult", value: { result: { case: "success", value: {} } } },
              }],
            },
          },
        },
      }),
    },
  });
  try {
    const handle = await service.startTurn(runFrame("turn-client-cancel"), io);
    await started.promise;
    await service.pushClientMessage({
      request_id: "request-turn-client-cancel",
      session_id: "session-1",
      turn_id: "turn-client-cancel",
      data_base64: Buffer.from(cancelMessage.toBinary()).toString("base64"),
    }, io);
    const cancelling = service.cancelRun({
      correlation_id: 41,
      request_id: "request-turn-client-cancel",
      turn_id: "turn-client-cancel",
      reason: { code: "user", message: "stop" },
    }, io);
    release.resolve();
    await cancelling;
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, "cancelled");
    assert.equal(settlement.reason, "user");
    assert.deepEqual(resolutionsSeen, [["tool-1"]]);
    const acks = frames.filter((frame) => frame.type === "turn_cancel_ack");
    assert.deepEqual(acks.map((frame) => frame.fields.response_to), [41]);
    assert.equal(acks[0].fields.status, "accepted");
    assert.equal(frames.filter((frame) => frame.type === "turn_end").length, 1);
  } finally {
    release.resolve();
    await service.close();
  }
});

function clientCancelMessage() {
  return new runtime.AgentClientMessage({
    message: {
      case: "conversationAction",
      value: new runtime.ConversationAction({
        action: {
          case: "cancelAction",
          value: {
            reason: "user",
            interruptedPendingToolCallResolutions: {
              resolutions: [{
                toolCallId: "tool-1",
                resolution: { case: "taskResult", value: { result: { case: "success", value: {} } } },
              }],
            },
          },
        },
      }),
    },
  });
}

test("shutdown cancel reuses an in-flight client cancel action without redelivery", async () => {
  const { host } = minimalHost();
  const started = Promise.withResolvers();
  const gate = Promise.withResolvers();
  const resolutionsSeen = [];
  let cancelActions = 0;
  const serveRun = async function* (_services, requests) {
    started.resolve();
    await gate.promise;
    for await (const message of requests) {
      if (
        message.message.case === "conversationAction" &&
        message.message.value.action?.case === "cancelAction"
      ) {
        cancelActions += 1;
        const resolutions = message.message.value.action.value.interruptedPendingToolCallResolutions;
        resolutionsSeen.push(resolutions?.resolutions.map((entry) => entry.toolCallId) ?? []);
        return;
      }
    }
  };
  const { owner, service } = ownerService({ host, serveRun });
  const frames = [];
  const io = collectingIo(frames);
  try {
    const handle = await service.startTurn(runFrame("turn-client-shutdown"), io);
    await started.promise;
    const active = owner.activeTurn("session-1");
    const original = active.adapter;
    const delivered = [];
    active.adapter = {
      ...original,
      deliverCancelAction: (...args) => {
        delivered.push(args[1]);
        return original.deliverCancelAction(...args);
      },
    };
    await service.pushClientMessage({
      request_id: "request-turn-client-shutdown",
      session_id: "session-1",
      turn_id: "turn-client-shutdown",
      data_base64: Buffer.from(clientCancelMessage().toBinary()).toString("base64"),
    }, io);
    await service.cancelRun({
      correlation_id: 51,
      request_id: "request-turn-client-shutdown",
      turn_id: "turn-client-shutdown",
      reason: { code: "shutdown", message: "stop for shutdown" },
    }, io);
    assert.deepEqual(delivered, [], "shutdown must not deliver a second cancel action");
    gate.resolve();
    const settlement = await handle.settled;
    assert.equal(settlement.outcome, "cancelled");
    assert.equal(settlement.reason, "user");
    assert.equal(cancelActions, 1);
    assert.deepEqual(resolutionsSeen, [["tool-1"]]);
    const acks = frames.filter((frame) => frame.type === "turn_cancel_ack");
    assert.deepEqual(acks.map((frame) => frame.fields.response_to), [51]);
    assert.equal(acks[0].fields.status, "accepted");
    assert.equal(frames.filter((frame) => frame.type === "turn_end").length, 1);
  } finally {
    gate.resolve();
    await service.close();
  }
});

test("EOF close preserves an in-flight client cancel action without aborting or dropping resolutions", async () => {
  const { host } = minimalHost();
  const started = Promise.withResolvers();
  const gate = Promise.withResolvers();
  const resolutionsSeen = [];
  let abortCount = 0;
  let cancelActions = 0;
  const serveRun = async function* (_services, requests, context) {
    context.signal.addEventListener("abort", () => {
      abortCount += 1;
    }, { once: true });
    started.resolve();
    await gate.promise;
    for await (const message of requests) {
      if (
        message.message.case === "conversationAction" &&
        message.message.value.action?.case === "cancelAction"
      ) {
        cancelActions += 1;
        const resolutions = message.message.value.action.value.interruptedPendingToolCallResolutions;
        resolutionsSeen.push(resolutions?.resolutions.map((entry) => entry.toolCallId) ?? []);
        return;
      }
    }
  };
  const { service } = ownerService({ host, serveRun });
  const frames = [];
  const io = collectingIo(frames);
  try {
    const handle = await service.startTurn(runFrame("turn-client-eof"), io);
    await started.promise;
    await service.pushClientMessage({
      request_id: "request-turn-client-eof",
      session_id: "session-1",
      turn_id: "turn-client-eof",
      data_base64: Buffer.from(clientCancelMessage().toBinary()).toString("base64"),
    }, io);
    const closing = service.close({ code: "lifecycle-ended", message: "stdin closed" });
    await delayed();
    gate.resolve();
    const result = await closing;
    const settlement = await handle.settled;
    assert.equal(abortCount, 0, "EOF close must not abort an in-flight client cancellation");
    assert.equal(cancelActions, 1);
    assert.deepEqual(resolutionsSeen, [["tool-1"]]);
    assert.equal(settlement.outcome, "cancelled");
    assert.equal(settlement.reason, "user");
    assert.equal(result.turns[0].settlement, "settled");
    assert.equal(frames.filter((frame) => frame.type === "turn_end").length, 1);
  } finally {
    gate.resolve();
    await service.close();
  }
});

test("shutdown close waits for an in-flight shutdown cancel action without forcing an abort", async () => {
  const { host } = minimalHost();
  const started = Promise.withResolvers();
  const gate = Promise.withResolvers();
  let abortCount = 0;
  let cancelActions = 0;
  const serveRun = async function* (_services, requests, context) {
    context.signal.addEventListener("abort", () => {
      abortCount += 1;
    }, { once: true });
    started.resolve();
    await gate.promise;
    for await (const message of requests) {
      if (
        message.message.case === "conversationAction" &&
        message.message.value.action?.case === "cancelAction"
      ) {
        cancelActions += 1;
        return;
      }
    }
  };
  const { service } = ownerService({ host, serveRun });
  const frames = [];
  const io = collectingIo(frames);
  try {
    const handle = await service.startTurn(runFrame("turn-shutdown-close"), io);
    await started.promise;
    await service.cancelRun({
      correlation_id: 61,
      request_id: "request-turn-shutdown-close",
      turn_id: "turn-shutdown-close",
      reason: { code: "shutdown", message: "stop for shutdown" },
    }, io);
    const closing = service.close({ code: "shutdown", message: "lifecycle shutdown" });
    await delayed();
    gate.resolve();
    const result = await closing;
    const settlement = await handle.settled;
    assert.equal(abortCount, 0, "close must not abort a delivered shutdown cancel action");
    assert.equal(cancelActions, 1);
    assert.equal(settlement.outcome, "cancelled");
    assert.equal(settlement.reason, "shutdown");
    assert.equal(result.turns[0].settlement, "settled");
    assert.equal(frames.filter((frame) => frame.type === "turn_end").length, 1);
  } finally {
    gate.resolve();
    await service.close();
  }
});
