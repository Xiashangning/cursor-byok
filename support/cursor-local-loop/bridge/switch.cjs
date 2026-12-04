// Model-switch coordination for the host application.
//
// The host frame path and the internal HostTurn path both land here. The real
// cancellation is the old serveRun's own cancelAction (submitted through its
// ControlledConversationActionManager), so the checkpoint and terminal are
// produced by the runtime exactly once.
"use strict";

const { protocolError } = require("./protocol.cjs");
const { validateExpectedCancellation } = require("../patches/switch.mjs");

function findActiveTurn(activeTurns, frame) {
  if (!activeTurns) return null;
  for (const record of activeTurns.values()) {
    if (record.requestId === frame.request_id && record.turnId === frame.turn_id) {
      return record;
    }
  }
  return null;
}

function createSwitchService(options) {
  if (!options || typeof options !== "object") {
    throw new TypeError("createSwitchService requires options");
  }
  const { sessions, storage, runtime } = options;
  for (const method of ["get", "lastEventId", "cancelForModelSwitch"]) {
    if (typeof sessions?.[method] !== "function") {
      throw new TypeError(`createSwitchService requires sessions.${method}`);
    }
  }
  if (!storage || typeof storage.exportLatestCheckpoint !== "function") {
    throw new TypeError("createSwitchService requires the host storage");
  }
  if (!runtime || typeof runtime.ConversationStateStructure?.fromBinary !== "function") {
    throw new TypeError("createSwitchService requires the extracted runtime");
  }
  const adopted = new Map();
  let host = null;

  function bindHost(value) {
    host = value;
  }

  async function sendCheckpointBlobs(io, frame, snapshot) {
    if (!io || !frame || !Array.isArray(snapshot?.blobs)) return;
    for (const blob of snapshot.blobs) {
      if (
        !blob ||
        typeof blob.hash !== "string" ||
        !/^[0-9a-f]{64}$/.test(blob.hash) ||
        !blob.bytes
      ) {
        continue;
      }
      await io.send("checkpoint_blob", {
        correlation_id: frame.correlation_id,
        hash: blob.hash,
        data_base64: Buffer.from(blob.bytes).toString("base64"),
      });
    }
  }

  function takeAdopted(sessionId) {
    const session = adopted.get(sessionId);
    if (session) adopted.delete(sessionId);
    return session || null;
  }

  function assertSessionOpen(session) {
    if (!session || typeof session.sessionId !== "string") {
      throw protocolError("stale-request", "switch target session is not open");
    }
  }

  async function exportSnapshot(session) {
    const lastEventId = sessions.lastEventId(session.sessionId);
    return storage.exportLatestCheckpoint(session.sessionId, { lastEventId });
  }

  async function checkpointBarrier(input) {
    if (!input || typeof input !== "object") {
      throw protocolError("protocol-error", "checkpointBarrier requires input");
    }
    if (input.switchRevision !== undefined && input.switchRevision !== null) {
      if (!Number.isInteger(input.switchRevision)) {
        throw protocolError("protocol-error", "checkpoint barrier revision must be an integer");
      }
    }
    if (input.mode === "export_latest") {
      assertSessionOpen(input.session);
      const snapshot = await exportSnapshot(input.session);
      await sendCheckpointBlobs(input.io, input.frame, snapshot);
      // Exporting the latest checkpoint also closes the Local capability when
      // the target is Official.
      if (host) {
        await host.closeSession(input.session, {
          code: "shutdown",
          message: "model switch to official",
        });
        options.onSessionClosed?.(input.session.sessionId);
      }
      return { mode: "export_latest", snapshot };
    }
    if (input.mode !== "reconcile_client") {
      throw protocolError("protocol-error", `unknown checkpoint barrier mode ${input.mode}`);
    }
    if (typeof input.openSession !== "function") {
      throw protocolError("protocol-error", "reconcile barrier requires openSession");
    }
    if (!input.expectedCancellation) {
      throw protocolError(
        "checkpoint-invalid",
        "reconcile barrier requires expected cancellation",
      );
    }
    const session = await input.openSession();
    const snapshot = await exportSnapshot(session);
    await sendCheckpointBlobs(input.io, input.frame, snapshot);
    validateExpectedCancellation({
      runtime,
      history: snapshot.history,
      blobs: snapshot.blobs,
      expected: input.expectedCancellation,
    });
    adopted.set(session.sessionId, session);
    return { mode: "reconcile_client", session, snapshot };
  }

  async function finishModelSwitch(input) {
    const { frame, activeTurns } = input;
    if (!frame || frame.reason?.code !== "model-switch") {
      throw protocolError("protocol-error", "finishModelSwitch requires reason model-switch");
    }
    if (!input.turn) {
      const record = findActiveTurn(activeTurns, frame);
      if (!record || typeof record.finishModelSwitch !== "function") {
        throw protocolError("stale-request", "finishModelSwitch target is not the active turn");
      }
      const sink = {
        // The real forwarder is the old serveRun checkpointHandler/out path,
        // which the Rust OutputHub adapter accepts. This adapter only satisfies
        // the HostTurn input contract.
        async emitCheckpoint() {},
      };
      return record.finishModelSwitch({
        switchId: frame.switch_id,
        switchRevision: frame.switch_revision,
        correlationId: frame.correlation_id,
        sink,
        reason: frame.reason,
        io: input.io ?? null,
      });
    }

    const record = input.turn;
    assertSessionOpen(record.session);
    if (record.turnId !== frame.turn_id || record.requestId !== frame.request_id) {
      throw protocolError("stale-request", "finishModelSwitch identity does not match");
    }
    const before = sessions.lastEventId(record.session.sessionId);
    // Mark the source turn before native cancellation writes its checkpoint.
    record.onModelSwitchCancel?.();
    await sessions.cancelForModelSwitch(
      record.session.sessionId,
      record.turnId,
      frame.switch_id,
    );
    // The host record settles only after the old turn_end was written, so a
    // target dispatch that follows is strictly after the old terminal.
    await record.settled;
    const drain = record.drainResult;
    if (drain?.status === "disconnected") {
      throw protocolError("client-disconnected", "model switch cannot continue with unconfirmed client Exec work");
    }
    if (!drain || drain.status !== "drained") {
      throw protocolError(
        "exec-drain-timeout",
        "model switch cannot continue before every issued Exec reached a real terminal",
      );
    }
    if (Array.isArray(drain.pendingExecIds) && drain.pendingExecIds.length > 0) {
      throw protocolError("exec-drain-timeout", "model switch still has pending Exec work");
    }
    const after = sessions.lastEventId(record.session.sessionId);
    if (BigInt(after) <= BigInt(before)) {
      throw protocolError(
        "switch-retry-required",
        "the cancelled Local turn produced no new checkpoint update",
      );
    }
    const checkpoint = await exportSnapshot(record.session);
    await sendCheckpointBlobs(input.io, frame, checkpoint);
    return { session: record.session, checkpoint };
  }

  return Object.freeze({
    bindHost,
    checkpointBarrier,
    finishModelSwitch,
    takeAdopted,
  });
}

module.exports = Object.freeze({ createSwitchService });
