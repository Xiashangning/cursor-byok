import test from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import { createRequire } from "node:module";

import switchesModule from "../switch.cjs";
import { validateExpectedCancellation } from "../../patches/switch.mjs";

const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");
const { createSwitchService } = switchesModule;
const { createTransportApplication } = require("../transport.cjs");
const { createTurnOwner } = require("../turn.cjs");

function hash(bytes) {
  return crypto.createHash("sha256").update(bytes).digest("hex");
}

function varint(value) {
  const bytes = [];
  let remaining = value;
  while (remaining >= 0x80) {
    bytes.push((remaining & 0x7f) | 0x80);
    remaining = Math.floor(remaining / 128);
  }
  bytes.push(remaining);
  return Buffer.from(bytes);
}

function field(number, value) {
  const tag = varint((number << 3) | 2);
  return Buffer.concat([tag, varint(value.length), value]);
}

function turnBytes(requestId, userBytes) {
  const user = userBytes ?? Buffer.alloc(0);
  const agent = Buffer.concat([
    field(1, Buffer.from(hash(user), "hex")),
    field(3, Buffer.from(requestId)),
  ]);
  return { turn: field(1, agent), user };
}

function stateWithTurn(requestId) {
  const { turn, user } = turnBytes(requestId);
  const blob = { hash: hash(turn), bytes: turn };
  const userBlob = { hash: hash(user), bytes: user };
  const state = new runtime.ConversationStateStructure({
    turns: [Buffer.from(blob.hash, "hex")],
    rootPromptMessagesJson: [Buffer.from(JSON.stringify({ role: "user", content: "hello" }))],
  });
  return { history: Buffer.from(state.toBinary()), blobs: [blob, userBlob] };
}

function serviceFixture(overrides = {}) {
  const calls = [];
  const session = {
    sessionId: "session-switch",
    lifecycleId: "lifecycle",
    closed: false,
    events: { getLastEventId: () => 5n },
  };
  const adopted = new Map();
  const fixture = {};
  const turns = {
    lastEventId: () => "5",
    finishModelSwitchSource: async (frame) => {
      calls.push({ kind: "source", frame });
      return { session: fixture.session };
    },
    adoptSession: (value) => {
      calls.push({ kind: "adopt", sessionId: value.sessionId });
      adopted.set(value.sessionId, value);
    },
    closeAdoptedSession: async (sessionId, reason) => {
      calls.push({ kind: "closeAdopted", sessionId, reason });
      adopted.delete(sessionId);
    },
    closeSession: async (value, reason) => {
      calls.push({ kind: "close", sessionId: value.sessionId, reason });
      adopted.delete(value.sessionId);
    },
    ...overrides.turns,
  };
  const storage = {
    exportLatestCheckpoint: async (sessionId, options) => {
      calls.push({ kind: "export", sessionId, options });
      return { sessionId, history: Buffer.from([1]), blobs: [], lastEventId: options.lastEventId ?? null };
    },
    ...overrides.storage,
  };
  const service = createSwitchService({ turns, storage, runtime });
  Object.assign(fixture, { service, calls, session, turns, storage, adopted });
  return fixture;
}

test("expected cancellation requires the last canonical turn to be the source request", () => {
  const { history, blobs } = stateWithTurn("old-request");
  assert.deepEqual(
    validateExpectedCancellation({
      runtime,
      history,
      blobs,
      expected: { switch_id: "sw", request_id: "old-request", turn_id: "old-turn", reason: "model-switch" },
    }).requestId,
    "old-request",
  );
  assert.throws(
    () =>
      validateExpectedCancellation({
        runtime,
        history,
        blobs,
        expected: { switch_id: "sw", request_id: "other", turn_id: "old-turn", reason: "model-switch" },
      }),
    /does not end with the cancelled source request/,
  );
  assert.throws(
    () =>
      validateExpectedCancellation({
        runtime,
        history,
        blobs: [],
        expected: { switch_id: "sw", request_id: "old-request", turn_id: "old-turn", reason: "model-switch" },
      }),
    (error) => error.code === "checkpoint-blob-missing",
  );
  const corrupt = [{ hash: blobs[0].hash, bytes: Buffer.from([9, 9]) }];
  assert.throws(
    () =>
      validateExpectedCancellation({
        runtime,
        history,
        blobs: corrupt,
        expected: { switch_id: "sw", request_id: "old-request", turn_id: "old-turn", reason: "model-switch" },
      }),
    (error) => error.code === "checkpoint-blob-invalid",
  );

  const shellTurn = field(2, Buffer.alloc(0));
  const shellHash = hash(shellTurn);
  const withShell = new runtime.ConversationStateStructure({
    turns: [Buffer.from(blobs[0].hash, "hex"), Buffer.from(shellHash, "hex")],
  });
  assert.equal(
    validateExpectedCancellation({
      runtime,
      history: Buffer.from(withShell.toBinary()),
      blobs: [...blobs, { hash: shellHash, bytes: shellTurn }],
      expected: { switch_id: "sw", request_id: "old-request", turn_id: "old-turn", reason: "model-switch" },
    }).requestId,
    "old-request",
  );
});

test("expected cancellation rejects a missing or forged inner blob", () => {
  const { history, blobs } = stateWithTurn("old-request");
  const expected = {
    switch_id: "sw",
    request_id: "old-request",
    turn_id: "old-turn",
    reason: "model-switch",
  };
  // Only the turn blob: the user message it references is missing.
  assert.throws(
    () =>
      validateExpectedCancellation({
        runtime,
        history,
        blobs: [blobs[0]],
        expected,
      }),
    (error) => error.code === "checkpoint-blob-missing",
  );
  // Forged inner bytes with the referenced hash.
  assert.throws(
    () =>
      validateExpectedCancellation({
        runtime,
        history,
        blobs: [blobs[0], { hash: blobs[1].hash, bytes: Buffer.from([9, 9]) }],
        expected,
      }),
    (error) => error.code === "checkpoint-blob-invalid",
  );
  // A valid but unreferenced prefetched blob still has to match its hash.
  assert.throws(
    () =>
      validateExpectedCancellation({
        runtime,
        history,
        blobs: [...blobs, { hash: "00".repeat(32), bytes: Buffer.from([1]) }],
        expected,
      }),
    (error) => error.code === "checkpoint-blob-invalid",
  );
  // A nested conversation state inside the user message must also be closed.
  const nested = new runtime.ConversationStateStructure({
    turns: [Buffer.from("11".repeat(32), "hex")],
  });
  const nestedBytes = Buffer.from(nested.toBinary());
  const user = field(10, Buffer.from(hash(nestedBytes), "hex"));
  const agent = Buffer.concat([
    field(1, Buffer.from(hash(user), "hex")),
    field(3, Buffer.from("old-request")),
  ]);
  const turn = field(1, agent);
  const state = new runtime.ConversationStateStructure({
    turns: [Buffer.from(hash(turn), "hex")],
  });
  assert.throws(
    () =>
      validateExpectedCancellation({
        runtime,
        history: Buffer.from(state.toBinary()),
        blobs: [
          { hash: hash(turn), bytes: turn },
          { hash: hash(user), bytes: user },
          { hash: hash(nestedBytes), bytes: nestedBytes },
        ],
        expected,
      }),
    (error) => error.code === "checkpoint-blob-missing",
  );
});

test("export_latest passes the session event cursor and closes the Local capability", async () => {
  const fixture = serviceFixture();
  const result = await fixture.service.checkpointBarrier({
    mode: "export_latest",
    session: fixture.session,
    switchId: "sw",
    switchRevision: 2,
  });
  assert.equal(result.mode, "export_latest");
  assert.deepEqual(fixture.calls[0], {
    kind: "export",
    sessionId: "session-switch",
    options: { lastEventId: "5" },
  });
  const closes = fixture.calls.filter((call) => call.kind === "close");
  assert.equal(closes.length, 1);
  assert.equal(closes[0].sessionId, "session-switch");
  assert.equal(closes[0].reason.code, "shutdown");
  assert.equal(closes[0].reason.message, "model switch to official");
});

test("reconcile_client validates the checkpoint and records the adopted session", async () => {
  const { history, blobs } = stateWithTurn("old-request");
  const fixture = serviceFixture({
    storage: {
      exportLatestCheckpoint: async (sessionId) => ({
        sessionId,
        history,
        blobs,
        lastEventId: "5",
      }),
    },
  });
  const opened = fixture.session;
  const result = await fixture.service.checkpointBarrier({
    mode: "reconcile_client",
    switchId: "sw",
    switchRevision: 1,
    expectedCancellation: {
      switch_id: "sw",
      request_id: "old-request",
      turn_id: "old-turn",
      reason: "model-switch",
    },
    openSession: async () => opened,
  });
  assert.equal("status" in result, false);
  assert.equal(result.session, opened);
  assert.equal(fixture.adopted.get("session-switch"), opened);
  assert.equal(fixture.calls.filter((call) => call.kind === "adopt").length, 1);
  assert.equal(fixture.calls.filter((call) => call.kind === "closeAdopted").length, 0);
});

test("reconcile_client closes an unclaimed adopted session once before reopening", async () => {
  const { history, blobs } = stateWithTurn("old-request");
  const fixture = serviceFixture({
    storage: {
      exportLatestCheckpoint: async (sessionId, options) => ({
        sessionId,
        history,
        blobs,
        lastEventId: options.lastEventId ?? "5",
      }),
    },
  });
  fixture.turns.adoptSession(fixture.session);
  const opened = { sessionId: "session-switch", lifecycleId: "lifecycle", closed: false };
  let opens = 0;
  const result = await fixture.service.checkpointBarrier({
    mode: "reconcile_client",
    switchId: "sw",
    switchRevision: 1,
    expectedCancellation: {
      switch_id: "sw",
      request_id: "old-request",
      turn_id: "old-turn",
      reason: "model-switch",
    },
    open: { context: { sessionId: "session-switch" }, prepare: { sessionId: "session-switch" } },
    openSession: async () => {
      opens += 1;
      return opened;
    },
  });
  assert.equal(result.session, opened);
  assert.equal(opens, 1);
  assert.equal(fixture.calls.filter((call) => call.kind === "closeAdopted").length, 1);
  assert.equal(fixture.calls.filter((call) => call.kind === "closeAdopted")[0].sessionId, "session-switch");
  assert.equal(fixture.adopted.get("session-switch"), opened);
});

test("reconcile_client validation failure closes the opened session once through the turn owner", async () => {
  const { history, blobs } = stateWithTurn("old-request");
  const calls = [];
  const sessions = {
    createHostedSession: async ({ context }) => ({
      lifecycleId: context.lifecycleId,
      sessionId: context.sessionId,
      closed: false,
    }),
    runTurn: async () => ({ events: (async function* () {})(), settled: new Promise(() => {}) }),
    cancelTurn: async () => ({ status: "cancelled" }),
    closeSession: async (session) => calls.push(["closeSession", session.sessionId]),
    lastEventId: () => "5",
  };
  const storage = {
    prepareSession: async ({ sessionId }) => ({ sessionId, status: "ready", error: null }),
    consumePreparedSessionStore: async ({ sessionId }) => ({ sessionId }),
    exportLatestCheckpoint: async (sessionId, options) => ({
      sessionId,
      history,
      blobs,
      lastEventId: options.lastEventId ?? null,
    }),
    closeSession: async (sessionId) => calls.push(["storageClose", sessionId]),
  };
  const turns = createTurnOwner({ lifecycleId: "lifecycle", sessions, storage });
  const switches = createSwitchService({ turns, storage, runtime });
  const host = createTransportApplication({ turns, barrier: switches, switches });
  const sent = [];
  await host.checkpointBarrier({
    lifecycle_id: "lifecycle",
    correlation_id: 1,
    request_id: "request-1",
    switch_id: "sw",
    switch_revision: 1,
    session_id: "session-reconcile",
    turn_id: null,
    mode: "reconcile_client",
    expected_cancellation: {
      switch_id: "sw",
      request_id: "other-request",
      turn_id: "old-turn",
      reason: "model-switch",
    },
    retry_context: "switch",
    allow_create: true,
    data_base64: "",
    model_selection: { kind: "local", id: "m", parameters: {} },
    model_config_fingerprint: "a".repeat(64),
    conversation_identity: { subagent_kind: null, parent_conversation_id: null, parent_tool_call_id: null },
    workspace_override: null,
  }, {
    send: async (type, fields) => sent.push([type, fields]),
    request: async () => {
      throw new Error("not used");
    },
  });
  const result = sent.at(-1);
  assert.equal(result[0], "checkpoint_result");
  assert.equal(result[1].error.code, "checkpoint-invalid");
  assert.deepEqual(calls, [
    ["closeSession", "session-reconcile"],
    ["storageClose", "session-reconcile"],
  ]);
});

test("finish_model_switch delegates source completion and forwards the checkpoint blobs", async () => {
  const blobBytes = Buffer.from("checkpoint-blob");
  const sent = [];
  const fixture = serviceFixture({
    storage: {
      exportLatestCheckpoint: async (sessionId, options) => {
        fixture.calls.push({ kind: "export", sessionId, options });
        return {
          sessionId,
          history: Buffer.from("history"),
          blobs: [{ hash: hash(blobBytes), bytes: blobBytes }],
          lastEventId: options.lastEventId,
        };
      },
    },
    turns: {
      lastEventId: () => "6",
      finishModelSwitchSource: async (frame) => {
        fixture.calls.push({ kind: "source", frame });
        return { session: fixture.session };
      },
    },
  });
  const frame = {
    switch_id: "sw",
    switch_revision: 1,
    request_id: "request-old",
    turn_id: "turn-old",
    correlation_id: 7,
    reason: { code: "model-switch", message: "switch" },
  };
  const result = await fixture.service.finishModelSwitch({
    frame,
    io: { send: async (type, fields) => sent.push({ type, fields }) },
  });
  assert.equal(result.session, fixture.session);
  assert.equal(result.checkpoint.sessionId, "session-switch");
  assert.deepEqual(fixture.calls.map((call) => call.kind), ["source", "export"]);
  assert.equal(fixture.calls[0].frame, frame);
  assert.deepEqual(sent, [{
    type: "checkpoint_blob",
    fields: {
      correlation_id: 7,
      hash: hash(blobBytes),
      data_base64: blobBytes.toString("base64"),
    },
  }]);
  const failing = serviceFixture({
    turns: {
      finishModelSwitchSource: async () => {
        throw Object.assign(new Error("cancel failed"), { code: "request-cancelled" });
      },
    },
  });
  await assert.rejects(
    failing.service.finishModelSwitch({ frame, io: { send: async () => {} } }),
    (error) => error.code === "request-cancelled",
  );
  assert.equal(failing.calls.length, 0);
});

test("finish_model_switch frame path cancels the active HostTurn before the provider", async () => {
  let eventId = "5";
  let cancelCalls = 0;
  let hostedDeferred = null;
  const calls = [];
  const sessions = {
    lastEventId: () => eventId,
    createHostedSession: async ({ context }) => ({
      lifecycleId: context.lifecycleId,
      sessionId: context.sessionId,
      store: { getConversationState: () => ({ toBinary: () => new Uint8Array() }) },
    }),
    runTurn: async (input) => {
      hostedDeferred = Promise.withResolvers();
      return { events: input.events, settled: hostedDeferred.promise };
    },
    cancelForModelSwitch: async (sessionId, turnId, switchId) => {
      calls.push({ kind: "cancel", sessionId, turnId, switchId });
      eventId = "6";
      hostedDeferred.resolve({ status: "cancelled" });
      return { status: "cancelled" };
    },
    cancelTurn: async (identity) => ({
      status: "cancelled",
      requestId: identity.requestId,
      turnId: identity.turnId,
      error: { code: "request-cancelled", message: "cancelled", retry: "never" },
    }),
    closeSession: async () => {},
  };
  const storage = {
    prepareSession: async (input) => ({ ...input, status: "ready", error: null }),
    consumePreparedSessionStore: async (prepared) => ({
      ...prepared,
      store: { getConversationState: () => ({ toBinary: () => new Uint8Array() }) },
    }),
    exportLatestCheckpoint: async (sessionId, options) => ({
      sessionId,
      history: Buffer.from([1]),
      blobs: [],
      lastEventId: options.lastEventId ?? null,
    }),
    closeSession: async () => {},
  };
  const turnsOwner = createTurnOwner({
    lifecycleId: "lifecycle",
    sessions,
    storage,
  });
  const switches = createSwitchService({ turns: turnsOwner, storage, runtime });
  const transport = createTransportApplication({
    turns: turnsOwner,
    barrier: { checkpointBarrier: async () => { throw new Error("not used"); } },
    switches,
  });
  const context = { lifecycleId: "lifecycle", sessionId: "session-switch" };
  const session = await turnsOwner.openSession({
    prepare: { sessionId: "session-switch", initialHistory: new Uint8Array() },
    context,
  });
  const turn = await turnsOwner.runTurn({
    session,
    context,
    requestId: "request-old",
    turnId: "turn-old",
    rawRunRequest: new Uint8Array(),
    signal: new AbortController().signal,
    events: (async function* () {})(),
    onModelSwitchCancel: () => { cancelCalls += 1; },
  });
  turn.setDrainResult({ status: "drained", pendingExecIds: [] });
  const sent = [];
  await transport.finishModelSwitch({
    lifecycle_id: "lifecycle",
    correlation_id: 1,
    switch_id: "sw",
    switch_revision: 3,
    request_id: "request-old",
    turn_id: "turn-old",
    reason: { code: "model-switch", message: "switch" },
  }, { send: async (type, fields) => sent.push({ type, fields }) });
  assert.equal(sent[0].type, "switch_model_result");
  assert.equal(sent[0].fields.status, "equal");
  assert.equal(sent[0].fields.session_id, "session-switch");
  assert.equal(sent[0].fields.last_event_id, "6");
  assert.equal(cancelCalls, 1);
  assert.deepEqual(calls[0], { kind: "cancel", sessionId: "session-switch", turnId: "turn-old", switchId: "sw" });
});

test("concurrent finish calls bind every checkpoint blob and result to their own correlation", async () => {
  const sent = { a: [], b: [] };
  const turns = new Map();
  const eventIds = { "session-a": 1, "session-b": 1 };
  const aCancel = Promise.withResolvers();
  const bCancel = Promise.withResolvers();
  const bStarted = Promise.withResolvers();
  const snapshots = new Map();
  const sessions = {
    createHostedSession: async ({ context }) => ({ ...context, closed: false }),
    runTurn: async () => ({
      events: (async function* () {})(),
      settled: new Promise(() => {}),
    }),
    cancelTurn: async () => ({ status: "cancelled" }),
    closeSession: async () => {},
    get: () => null,
    lastEventId: (sessionId) => String(eventIds[sessionId]),
    cancelForModelSwitch: async (sessionId) => {
      if (sessionId === "session-a") {
        await aCancel.promise;
      } else {
        bStarted.resolve();
        await bCancel.promise;
      }
      eventIds[sessionId] += 1;
      turns.get(sessionId).settle({ status: "cancelled" });
      return { status: "cancelled" };
    },
  };
  const storage = {
    prepareSession: async ({ sessionId }) => ({ sessionId, status: "ready" }),
    consumePreparedSessionStore: async ({ sessionId }) => ({ sessionId }),
    exportLatestCheckpoint: async (sessionId, options) => snapshots.get(sessionId)(options),
    closeSession: async () => {},
  };
  for (const name of ["a", "b"]) {
    const sessionId = `session-${name}`;
    const first = Buffer.from(`checkpoint-${name}-1`);
    const second = Buffer.from(`checkpoint-${name}-2`);
    snapshots.set(sessionId, (options) => ({
      sessionId,
      history: Buffer.from(`history-${name}`),
      blobs: [
        { hash: hash(first), bytes: first },
        { hash: hash(second), bytes: second },
      ],
      lastEventId: options.lastEventId,
    }));
  }
  const turnsOwner = createTurnOwner({ lifecycleId: "lifecycle", sessions, storage });
  const switches = createSwitchService({ turns: turnsOwner, storage, runtime });
  const host = createTransportApplication({
    turns: turnsOwner,
    switches,
    barrier: { checkpointBarrier: async () => { throw new Error("not used"); } },
  });
  for (const name of ["a", "b"]) {
    const sessionId = `session-${name}`;
    const context = { lifecycleId: "lifecycle", sessionId };
    const session = await host.openSession({
      prepare: { sessionId },
      context,
    });
    const turn = await host.runTurn({
      session,
      context,
      requestId: `request-${name}`,
      turnId: `turn-${name}`,
      rawRunRequest: new Uint8Array(),
      switchRevision: null,
      signal: new AbortController().signal,
    });
    turn.setDrainResult({ status: "drained", pendingExecIds: [] });
    turns.set(sessionId, turn);
  }

  const finish = (name, correlationId) => host.finishModelSwitch(
    {
      switch_id: `switch-${name}`,
      switch_revision: 1,
      request_id: `request-${name}`,
      turn_id: `turn-${name}`,
      correlation_id: correlationId,
      reason: { code: "model-switch", message: "switch" },
    },
    { send: async (type, fields) => sent[name].push({ type, ...fields }) },
  );
  const finishingA = finish("a", 101);
  const finishingB = finish("b", 102);
  await bStarted.promise;
  aCancel.resolve();
  await finishingA;
  bCancel.resolve();
  await finishingB;

  for (const [name, correlationId] of [["a", 101], ["b", 102]]) {
    const frames = sent[name];
    const blobs = frames.filter((frame) => frame.type === "checkpoint_blob");
    const snapshot = await snapshots.get(`session-${name}`)({ lastEventId: "2" });
    assert.equal(blobs.length, 2);
    assert.deepEqual(blobs.map((frame) => frame.correlation_id), [correlationId, correlationId]);
    assert.deepEqual(
      blobs.map((frame) => [frame.hash, Buffer.from(frame.data_base64, "base64")]),
      snapshot.blobs.map((blob) => [blob.hash, blob.bytes]),
    );
    const result = frames.find((frame) => frame.type === "switch_model_result");
    assert.equal(result.response_to, correlationId);
    assert.equal(result.status, "equal");
    assert.equal(result.error, null);
    assert.equal(Buffer.from(result.data_base64, "base64").toString(), `history-${name}`);
    assert.equal(sent[name === "a" ? "b" : "a"].some((frame) => frame.response_to === correlationId), false);
  }
});

test("concurrent finish cancellation cannot clear another call's correlation", async () => {
  const sent = { a: [], b: [] };
  const turns = new Map();
  let bEventId = 1;
  const aCancel = Promise.withResolvers();
  const bCancel = Promise.withResolvers();
  const bStarted = Promise.withResolvers();
  const sessions = {
    createHostedSession: async ({ context }) => ({ ...context, closed: false }),
    runTurn: async () => ({
      events: (async function* () {})(),
      settled: new Promise(() => {}),
    }),
    cancelTurn: async () => ({ status: "cancelled" }),
    closeSession: async () => {},
    get: () => null,
    lastEventId: (sessionId) => sessionId === "session-b" ? String(bEventId) : "1",
    cancelForModelSwitch: async (sessionId) => {
      if (sessionId === "session-a") {
        await aCancel.promise;
      } else {
        bStarted.resolve();
        await bCancel.promise;
      }
      if (sessionId === "session-a") {
        throw Object.assign(new Error("cancel failed"), { code: "request-cancelled" });
      }
      bEventId += 1;
      turns.get(sessionId).settle({ status: "cancelled" });
      return { status: "cancelled" };
    },
  };
  const bytes = Buffer.from("checkpoint-b");
  const storage = {
    prepareSession: async ({ sessionId }) => ({ sessionId, status: "ready" }),
    consumePreparedSessionStore: async ({ sessionId }) => ({ sessionId }),
    exportLatestCheckpoint: async (sessionId, options) => ({
      sessionId,
      history: Buffer.from("history-b"),
      blobs: [{ hash: hash(bytes), bytes }],
      lastEventId: options.lastEventId,
    }),
    closeSession: async () => {},
  };
  const turnsOwner = createTurnOwner({ lifecycleId: "lifecycle", sessions, storage });
  const switches = createSwitchService({ turns: turnsOwner, storage, runtime });
  const host = createTransportApplication({
    turns: turnsOwner,
    switches,
    barrier: { checkpointBarrier: async () => { throw new Error("not used"); } },
  });
  for (const name of ["a", "b"]) {
    const sessionId = `session-${name}`;
    const context = { lifecycleId: "lifecycle", sessionId };
    const session = await host.openSession({ prepare: { sessionId }, context });
    const turn = await host.runTurn({
      session,
      context,
      requestId: `request-${name}`,
      turnId: `turn-${name}`,
      rawRunRequest: new Uint8Array(),
      switchRevision: null,
      signal: new AbortController().signal,
    });
    turn.setDrainResult({ status: "drained", pendingExecIds: [] });
    turns.set(sessionId, turn);
  }
  const finish = (name, correlationId) => host.finishModelSwitch(
    {
      switch_id: `switch-${name}`,
      switch_revision: 1,
      request_id: `request-${name}`,
      turn_id: `turn-${name}`,
      correlation_id: correlationId,
      reason: { code: "model-switch", message: "switch" },
    },
    { send: async (type, fields) => sent[name].push({ type, ...fields }) },
  );
  const finishingA = finish("a", 201);
  const finishingB = finish("b", 202);
  await bStarted.promise;
  aCancel.resolve();
  await finishingA;
  bCancel.resolve();
  await finishingB;

  const failed = sent.a.find((frame) => frame.type === "switch_model_result");
  assert.equal(failed.response_to, 201);
  assert.equal(failed.status, "error");
  assert.equal(failed.error.code, "request-cancelled");
  assert.equal(sent.a.some((frame) => frame.type === "checkpoint_blob"), false);
  const blob = sent.b.find((frame) => frame.type === "checkpoint_blob");
  assert.ok(blob);
  assert.equal(blob.correlation_id, 202);
  assert.equal(Buffer.from(blob.data_base64, "base64").toString(), "checkpoint-b");
  const succeeded = sent.b.find((frame) => frame.type === "switch_model_result");
  assert.equal(succeeded.response_to, 202);
  assert.equal(succeeded.status, "equal");
  assert.equal(succeeded.error, null);
});
