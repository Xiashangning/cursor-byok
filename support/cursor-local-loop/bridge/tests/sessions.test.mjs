// Focused coverage for the official AgentHost session/turn registration layer.
// It drives the real extracted host with a scripted adapter and does not
// exercise the client transport, which phase 3/4 own.
import test from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");
const { createSessionHost } = require("../entrypoint.cjs");

const LIFECYCLE = "lifecycle-sessions";

function rootContext(sessionId) {
  return { lifecycleId: LIFECYCLE, sessionId };
}

function childContext(sessionId, parentConversationId, parentToolCallId, rootConversationId) {
  return {
    lifecycleId: LIFECYCLE,
    sessionId,
    conversationIdentity: {
      subagentKind: "generalPurpose",
      parentConversationId,
      parentToolCallId,
      rootConversationId,
    },
  };
}

function storeFor(sessionId) {
  return runtime.createAgentSessionStore(sessionId, new runtime.InMemoryBlobStore());
}

function action(text = "hello") {
  return new runtime.ConversationAction({
    action: { case: "userMessageAction", value: { userMessage: text } },
  });
}

async function runTurn(host, record, overrides = {}) {
  const context = overrides.context ?? rootContext(record.sessionId);
  const state = record.store.getConversationState();
  const turnAction = overrides.action ?? action();
  const turn = await host.sessions.runTurn({
    session: record,
    context,
    requestId: overrides.requestId ?? "request-1",
    turnId: overrides.turnId ?? "turn-1",
    rawRunRequest: new Uint8Array(),
    switchRevision: null,
    signal: overrides.signal ?? new AbortController().signal,
  });
  const runner = host.runnerFor(record.sessionId, {
    requestId: overrides.requestId ?? "request-1",
    turnId: overrides.turnId ?? "turn-1",
  });
  const running = runner.run({
    ctx: runtime.createContext(),
    request: new runtime.AgentRunRequest({ conversationState: state, action: turnAction }),
    initialHistory: state.toBinary(),
    action: turnAction,
    modelDetails: new runtime.ModelDetails({ modelId: "byok-model" }),
    conversationActionManager: new runtime.ControlledConversationActionManager(),
    runOptions: overrides.runOptions ?? { harness: "seam-harness" },
    checkpointHandler: { async handleCheckpoint() {} },
    listener: { async sendUpdate() {}, async query() {}, close() {} },
    resources: { entries: () => [], get: () => undefined },
    blobStore: new runtime.InMemoryBlobStore(),
    mcpTools: [],
  });
  return { turn, running };
}

test("official host registers a root session and executes sendAction turns", async () => {
  const runs = [];
  const host = createSessionHost({
    lifecycleId: LIFECYCLE,
    adapter: {
      async run(args) {
        runs.push(args);
      },
    },
  });
  try {
    const record = await host.sessions.createHostedSession({
      context: rootContext("root-session"),
      store: storeFor("root-session"),
    });
    assert.equal(record.hosted.parent, undefined);

    const { turn, running } = await runTurn(host, record);
    await running;
    assert.deepEqual(await turn.settled, {
      status: "completed",
      requestId: "request-1",
      turnId: "turn-1",
      usage: null,
      error: null,
    });
    assert.equal(runs.length, 1);
    assert.equal(runs[0].runOptions.harness, "seam-harness");
    const cases = [];
    for (let eventId = 1n; eventId <= record.events.getLastEventId(); eventId += 1n) {
      cases.push(record.events.findEventById(eventId).event.case);
    }
    assert.ok(cases.includes("turnStarted"));
    assert.ok(cases.includes("turnSettled"));
  } finally {
    await host.sessions.closeLifecycle();
  }
});

test("a parent steers its active child once using the actual generation id", async () => {
  const release = Promise.withResolvers();
  const started = new Map(["root-steer", "child-steer", "unrelated"].map((id) => [id, Promise.withResolvers()]));
  const receivers = new Map();
  const desktopMessages = [];
  let desktopFailure = false;
  const host = createSessionHost({
    lifecycleId: LIFECYCLE,
    desktopBridge: {
      async sendMessage(input) {
        desktopMessages.push(input);
        if (desktopFailure) throw new Error("desktop_bridge_unavailable");
        const messageId = `native-steer-${desktopMessages.length}`;
        const target = await started.get(input.agentId).promise;
        const nativeAction = new runtime.ConversationAction({ action: {
          case: "injectContextAction",
          value: {
            injectionId: messageId,
            expectedRunId: target.runOptions.generationUUID,
            payload: { case: "userContext", value: { userMessage: { text: input.message, messageId } } },
          },
        } });
        host.sessions.observeConversationAction(input.agentId, target.runOptions.generationUUID, nativeAction);
        target.conversationActionManager.submitConversationAction(nativeAction);
      },
    },
    adapter: {
      async run(args) {
        const id = args.runOptions.conversationId;
        const receiver = new runtime.RemoteConversationActionManager(
          args.ctx, new runtime.BoundedConversationActionMailbox(32), () => {},
          { contextInjection: {
            activeRunId: args.runOptions.generationUUID,
            onInjectionStateChange(injectionId, state) {
              void args.interactionListener.sendUpdate(args.ctx, runtime.InteractionUpdate.fromJson({
                contextInjectionState: { injectionId, state: { [state.kind]: state.kind === "rejected" ? { reason: state.reason } : {} } },
              }));
            },
          } },
        );
        receivers.set(id, receiver);
        const pump = args.conversationActionManager.run(args.ctx, { write: async (value) => receiver.push(value) });
        started.get(id).resolve(args);
        await release.promise;
        args.conversationActionManager.close();
        receiver.endRun();
        await pump;
      },
    },
  });
  const running = [];
  try {
    for (const id of started.keys()) {
      const context = id === "child-steer" ? childContext(id, "root-steer", "spawn-tool", "root-steer") : rootContext(id);
      const record = await host.sessions.createHostedSession({ context, store: storeFor(id) });
      const run = await runTurn(host, record, { context, requestId: `request-${id}`, turnId: `bridge-${id}`, runOptions: { conversationId: id, generationUUID: `request-${id}` } });
      running.push(run.running);
    }
    const source = await started.get("root-steer").promise;
    const target = await started.get("child-steer").promise;
    await started.get("unrelated").promise;
    assert.notEqual(target.runOptions.generationUUID, "request-child-steer");
    const input = { sourceSessionId: "root-steer", sourceRunId: source.runOptions.generationUUID, agentId: "child-steer", message: "switch to the parser case", toolCallId: "steer-call" };
    const receipt = await host.sessions.sendMessageToAgent(input);
    assert.equal(receipt.status, "queued");
    assert.equal(receipt.run_id, target.runOptions.generationUUID);
    assert.deepEqual(await host.sessions.sendMessageToAgent(input), receipt);
    assert.equal(desktopMessages.length, 1);
    assert.equal(desktopMessages[0].message, input.message);
    assert.equal(receipt.injection_id, "native-steer-1");
    const receiver = receivers.get("child-steer");
    const delivered = await receiver.pop(target.ctx);
    assert.equal(delivered.action.value.userMessage.text, input.message);
    assert.equal(delivered.action.value.userMessage.sentByAgentId, "root-steer");
    assert.equal(receiver.getInjectionState(receipt.injection_id).kind, "delivered");
    assert.equal(await receiver.pop(target.ctx), undefined);
    assert.equal(target.ctx.signal.aborted, false);
    await assert.rejects(host.sessions.sendMessageToAgent({ ...input, message: "different" }), /steer_identity_conflict/);
    await assert.rejects(host.sessions.sendMessageToAgent({ ...input, toolCallId: "other", agentId: "unrelated" }), /target_not_child/);
    await assert.rejects(host.sessions.sendMessageToAgent({ ...input, sourceRunId: "request-root-steer" }), /source_run_ended/);
    desktopFailure = true;
    const failed = { ...input, toolCallId: "failed-send", message: "do not deliver invisibly" };
    await assert.rejects(host.sessions.sendMessageToAgent(failed), /desktop_bridge_unavailable/);
    await assert.rejects(host.sessions.sendMessageToAgent(failed), /desktop_bridge_unavailable/);
    assert.equal(desktopMessages.length, 2);
    assert.equal(await receiver.pop(target.ctx), undefined);
    desktopFailure = false;
    const retried = await host.sessions.sendMessageToAgent({ ...input, toolCallId: "later-send", message: "after transport recovery" });
    assert.equal(retried.injection_id, "native-steer-3");
    assert.equal((await receiver.pop(target.ctx)).action.value.userMessage.text, "after transport recovery");
    release.resolve();
    await Promise.all(running);
    await assert.rejects(host.sessions.sendMessageToAgent(input), /source_run_ended/);
  } finally {
    release.resolve();
    await Promise.allSettled(running);
    await host.sessions.closeLifecycle();
  }
});

test("official host receives complete parent lineage and derives the root", async () => {
  const host = createSessionHost({
    lifecycleId: LIFECYCLE,
    adapter: { async run() {} },
  });
  try {
    const root = await host.sessions.createHostedSession({
      context: rootContext("root-session"),
      store: storeFor("root-session"),
    });
    const child = await host.sessions.createHostedSession({
      context: childContext("child-session", "root-session", "call-child", null),
      store: storeFor("child-session"),
    });
    const grandchild = await host.sessions.createHostedSession({
      context: childContext("grandchild-session", "child-session", "call-grandchild", null),
      store: storeFor("grandchild-session"),
    });
    assert.deepEqual(child.hosted.parent, {
      parentSessionId: "root-session",
      parentToolCallId: "call-child",
      rootSessionId: "root-session",
    });
    assert.deepEqual(grandchild.hosted.parent, {
      parentSessionId: "child-session",
      parentToolCallId: "call-grandchild",
      rootSessionId: "root-session",
    });
    assert.equal(root.hosted.parent, undefined);
  } finally {
    await host.sessions.closeLifecycle();
  }
});

test("incomplete child identity is rejected before a session is registered", async () => {
  const host = createSessionHost({
    lifecycleId: LIFECYCLE,
    adapter: { async run() {} },
  });
  try {
    await assert.rejects(
      () =>
        host.sessions.createHostedSession({
          context: {
            lifecycleId: LIFECYCLE,
            sessionId: "child-session",
            conversationIdentity: {
              subagentKind: "generalPurpose",
              parentConversationId: "root-session",
              parentToolCallId: null,
              rootConversationId: null,
            },
          },
          store: storeFor("child-session"),
        }),
      (error) =>
        error.code === "conversation-identity-incomplete" &&
        /parent conversation and parent tool call/.test(error.message),
    );
    assert.equal(host.sessions.get("child-session"), null);
  } finally {
    await host.sessions.closeLifecycle();
  }
});

test("official turn interruption settles the serveRun turn as cancelled", async () => {
  let started;
  const cancellations = [];
  const runStarted = new Promise((resolve) => {
    started = resolve;
  });
  const host = createSessionHost({
    lifecycleId: LIFECYCLE,
    backgroundShells: {
      async cancelSubtree(sessionIds) {
        cancellations.push([...sessionIds]);
      },
    },
    adapter: {
      async run({ ctx }) {
        started();
        await new Promise((resolve) => {
          if (ctx.signal.aborted) return resolve();
          ctx.signal.addEventListener("abort", resolve, { once: true });
        });
        throw new Error("turn aborted");
      },
    },
  });
  try {
    const record = await host.sessions.createHostedSession({
      context: rootContext("root-session"),
      store: storeFor("root-session"),
    });
    const { turn, running } = await runTurn(host, record);
    await runStarted;
    const settlement = await host.sessions.cancelTurn(
      { sessionId: "root-session", requestId: "request-1", turnId: "turn-1" },
      { code: "user", message: "stop" },
    );
    assert.equal(settlement.status, "cancelled");
    await running;
    assert.equal((await turn.settled).status, "cancelled");
    assert.deepEqual(cancellations, [], "ordinary main-agent Stop must not cascade into background work");
  } finally {
    await host.sessions.closeLifecycle();
  }
});

test("client-side child toolCall target interrupts its official session without closing the root", async () => {
  let started;
  const cancellations = [];
  const runStarted = new Promise((resolve) => {
    started = resolve;
  });
  const host = createSessionHost({
    lifecycleId: LIFECYCLE,
    backgroundShells: {
      async cancelSubtree(sessionIds) {
        cancellations.push([...sessionIds]);
      },
    },
    adapter: {
      async run({ ctx }) {
        started();
        await new Promise((resolve) => {
          if (ctx.signal.aborted) return resolve();
          ctx.signal.addEventListener("abort", resolve, { once: true });
        });
      },
    },
  });
  try {
    const root = await host.sessions.createHostedSession({
      context: rootContext("root-session"),
      store: storeFor("root-session"),
    });
    const lineage = childContext("child-session", "root-session", "call-child", null);
    const child = await host.sessions.createHostedSession({
      context: lineage,
      store: storeFor("child-session"),
    });
    const runningChild = await runTurn(host, child, { context: lineage });
    await runStarted;
    const interrupted = await host.sessions.interruptSessionTree("call-child", {
      code: "user",
      message: "stop the child",
    });
    assert.equal(interrupted.sessionId, "child-session");
    assert.equal(interrupted.interrupted, true);
    assert.deepEqual(cancellations, [["child-session"]]);
    await runningChild.running;
    assert.equal((await runningChild.turn.settled).status, "cancelled");
    assert.equal(host.sessions.get("root-session"), root);
    assert.equal(root.closed, false);
    assert.deepEqual(await host.sessions.interruptSessionTree("missing-child", {
      code: "user",
      message: "unknown target",
    }), { interrupted: false, sessionId: null });
  } finally {
    await host.sessions.closeLifecycle();
  }
});

test("resume registers new Task aliases without changing the child's owning parent", async () => {
  const host = createSessionHost({ lifecycleId: LIFECYCLE, adapter: { async run() {} } });
  try {
    const child = await host.sessions.createHostedSession({
      context: childContext("child", "root", "spawn-call", "root"), store: storeFor("child"),
    });
    const resumed = await runTurn(host, child, {
      context: childContext("child", "root", "resume-call", "root"),
    });
    await resumed.running;
    assert.equal((await resumed.turn.settled).status, "completed");
    assert.equal(child.hosted.parent.parentToolCallId, "spawn-call");
    for (const alias of ["spawn-call", "resume-call"]) {
      assert.equal((await host.sessions.interruptSessionTree(alias, { code: "user" })).sessionId, "child");
    }
    await assert.rejects(host.sessions.createHostedSession({
      context: childContext("other-child", "root", "resume-call", "root"), store: storeFor("other-child"),
    }), { code: "conversation-identity-inconsistent" });
    // A rejected registration must not leave an orphan official session behind.
    const other = await host.sessions.createHostedSession({
      context: childContext("other-child", "root", "other-call", "root"), store: storeFor("other-child"),
    });
    assert.equal(other.hosted.parent.parentToolCallId, "other-call");
    await assert.rejects(runTurn(host, child, {
      context: childContext("child", "different-root", "foreign-call", "different-root"),
      requestId: "foreign-request", turnId: "foreign-turn",
    }), { code: "conversation-identity-inconsistent" });
  } finally { await host.sessions.closeLifecycle(); }
});

test("resume appends subagentStarted with the parent's active hosted turn id", async () => {
  let host;
  let parent;
  let parentRun;
  let recordedEvent;
  let recorded = false;
  host = createSessionHost({
    lifecycleId: LIFECYCLE,
    adapter: { async run(args) {
      if (args.runOptions.conversationId !== "parent") return;
      parentRun = args;
      recorded = host.sessions.recordSubagentStarted(
        childContext("child", "parent", "resume-call", "parent"),
        "child",
      );
      recordedEvent = parent.events.findEventById(parent.events.getLastEventId());
    } },
  });
  try {
    parent = await host.sessions.createHostedSession({ context: rootContext("parent"), store: storeFor("parent") });
    await host.sessions.createHostedSession({ context: childContext("child", "parent", "spawn-call", "parent"), store: storeFor("child") });
    const before = parent.events.getLastEventId();
    const { turn, running } = await runTurn(host, parent, {
      turnId: "parent-transport-turn",
      runOptions: { conversationId: "parent" },
    });
    await running;
    assert.equal((await turn.settled).status, "completed");
    assert.equal(recorded, true);
    assert.ok(parent.events.getLastEventId() > before);
    assert.equal(recordedEvent.event.case, "subagentStarted");
    assert.ok(parentRun.runOptions.generationUUID);
    assert.notEqual(parentRun.runOptions.generationUUID, "parent-transport-turn");
    assert.deepEqual(recordedEvent.event.value, {
      turnId: parentRun.runOptions.generationUUID,
      parentToolCallId: "resume-call",
      childSessionId: "child",
      rootSessionId: "parent",
    });
  } finally { await host.sessions.closeLifecycle(); }
});

test("lifecycle close asks the background shell registry to clean every live session", async () => {
  const calls = [];
  const host = createSessionHost({
    lifecycleId: LIFECYCLE,
    backgroundShells: { async cancelSubtree(sessionIds) { calls.push([...sessionIds].sort()); } },
    adapter: { async run() {} },
  });
  await host.sessions.createHostedSession({ context: rootContext("root"), store: storeFor("root") });
  await host.sessions.createHostedSession({
    context: childContext("child", "root", "spawn", "root"), store: storeFor("child"),
  });
  await host.sessions.closeLifecycle();
  assert.deepEqual(calls, [["child", "root"]]);
});
