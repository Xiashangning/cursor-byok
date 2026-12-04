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
  let eventId = "5";
  const sessions = {
    get: (id) => (id === session.sessionId ? session : null),
    lastEventId: () => eventId,
    cancelForModelSwitch: async (sessionId, turnId, switchId) => {
      calls.push({ kind: "cancel", sessionId, turnId, switchId });
      eventId = "6";
      return { status: "cancelled" };
    },
    ...overrides.sessions,
  };
  const storage = {
    exportLatestCheckpoint: async (sessionId, options) => {
      calls.push({ kind: "export", sessionId, options });
      return { sessionId, history: Buffer.from([1]), blobs: [], lastEventId: options.lastEventId ?? null };
    },
    ...overrides.storage,
  };
  const service = createSwitchService({ sessions, storage, runtime });
  return { service, calls, session, sessions, storage };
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
  const closed = [];
  fixture.service.bindHost({
    closeSession: async (session, reason) => closed.push({ session, reason }),
  });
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
  assert.equal(closed.length, 1);
  assert.equal(closed[0].reason.code, "shutdown");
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
  assert.equal(fixture.service.takeAdopted("session-switch"), opened);
  assert.equal(fixture.service.takeAdopted("session-switch"), null);
});

test("finish_model_switch reaches HostTurn and requires drained Exec", async () => {
  const fixture = serviceFixture();
  const closed = [];
  fixture.service.bindHost({
    closeSession: async (session) => closed.push(session),
  });
  const session = fixture.session;
  let cancelledMirror = 0;
  const record = {
    session,
    requestId: "request-old",
    turnId: "turn-old",
    drainResult: { status: "drained", pendingExecIds: [] },
    settled: Promise.resolve({ status: "cancelled" }),
    onModelSwitchCancel: () => {
      cancelledMirror += 1;
    },
  };
  const result = await fixture.service.finishModelSwitch({
    frame: {
      switch_id: "sw",
      switch_revision: 1,
      request_id: "request-old",
      turn_id: "turn-old",
      reason: { code: "model-switch", message: "switch" },
    },
    turn: record,
  });
  assert.equal(result.session, session);
  assert.equal(result.checkpoint.sessionId, "session-switch");
  assert.equal(fixture.calls[0].kind, "cancel");
  assert.equal(fixture.calls[0].switchId, "sw");
  assert.equal(cancelledMirror, 1);
  // The completion is not the close step: Rust closes the Local capability
  // with the export_latest barrier before dispatching Official.
  assert.equal(closed.length, 0);

  for (const [status, code] of [["timeout", "exec-drain-timeout"], ["disconnected", "client-disconnected"]]) {
  record.drainResult = { status, pendingExecIds: [4] };
  await assert.rejects(
    fixture.service.finishModelSwitch({
      frame: {
        switch_id: "sw",
        switch_revision: 2,
        request_id: "request-old",
        turn_id: "turn-old",
        reason: { code: "model-switch", message: "switch" },
      },
      turn: record,
    }),
    (error) => error.code === code,
  );
  }
});

test("finish_model_switch frame path calls the active HostTurn before the provider", async () => {
  const fixture = serviceFixture();
  const seen = [];
  const activeTurns = new Map([
    [
      "session-switch",
      {
        requestId: "request-old",
        turnId: "turn-old",
        finishModelSwitch: async (input) => {
          seen.push(input);
          return { session: fixture.session, checkpoint: { history: new Uint8Array([9]) } };
        },
      },
    ],
  ]);
  const result = await fixture.service.finishModelSwitch({
    frame: {
      switch_id: "sw",
      switch_revision: 3,
      request_id: "request-old",
      turn_id: "turn-old",
      reason: { code: "model-switch", message: "switch" },
    },
    activeTurns,
  });
  assert.equal(result.session, fixture.session);
  assert.equal(seen.length, 1);
  assert.equal(seen[0].switchId, "sw");
  assert.equal(seen[0].switchRevision, 3);
  assert.equal(typeof seen[0].sink.emitCheckpoint, "function");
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
  const switches = createSwitchService({ sessions, storage, runtime });
  const host = createTransportApplication({
    sessions,
    storage,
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
  const switches = createSwitchService({ sessions, storage, runtime });
  const host = createTransportApplication({
    sessions,
    storage,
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
