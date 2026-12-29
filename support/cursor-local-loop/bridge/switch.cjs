// Model-switch checkpoint/adoption adapter for the host application.
//
// Turn cancellation, authoritative settlement, drain, and session close are
// owned by the turn host (turn.cjs). This module keeps checkpoint export,
// blob correlation, expected-cancellation validation, and adoption requests.
"use strict";

const { protocolError } = require("./protocol.cjs");
const { validateExpectedCancellation } = require("../patches/switch.mjs");

const REQUIRED_TURN_METHODS = [
  "finishModelSwitchSource",
  "adoptSession",
  "closeAdoptedSession",
  "closeSession",
  "lastEventId",
];

function createSwitchService(options) {
  if (!options || typeof options !== "object") {
    throw new TypeError("createSwitchService requires options");
  }
  const { turns, storage, runtime } = options;
  for (const method of REQUIRED_TURN_METHODS) {
    if (typeof turns?.[method] !== "function") {
      throw new TypeError(`createSwitchService requires turns.${method}`);
    }
  }
  if (!storage || typeof storage.exportLatestCheckpoint !== "function") {
    throw new TypeError("createSwitchService requires the host storage");
  }
  if (!runtime || typeof runtime.ConversationStateStructure?.fromBinary !== "function") {
    throw new TypeError("createSwitchService requires the extracted runtime");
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

  function assertSessionOpen(session) {
    if (!session || typeof session.sessionId !== "string") {
      throw protocolError("stale-request", "switch target session is not open");
    }
  }

  async function exportSnapshot(session) {
    const lastEventId = turns.lastEventId(session.sessionId);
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
      await turns.closeSession(input.session, {
        code: "shutdown",
        message: "model switch to official",
      });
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
    const sessionId = input.open?.context?.sessionId ?? input.open?.prepare?.sessionId;
    if (sessionId) {
      await turns.closeAdoptedSession(sessionId, {
        code: "shutdown",
        message: "discarding unclaimed adopted session",
      });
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
    turns.adoptSession(session);
    return { mode: "reconcile_client", session, snapshot };
  }

  async function finishModelSwitch(input) {
    const { frame } = input;
    if (!frame || frame.reason?.code !== "model-switch") {
      throw protocolError("protocol-error", "finishModelSwitch requires reason model-switch");
    }
    const { session } = await turns.finishModelSwitchSource(frame);
    const checkpoint = await exportSnapshot(session);
    await sendCheckpointBlobs(input.io, frame, checkpoint);
    return { session, checkpoint };
  }

  return Object.freeze({
    checkpointBarrier,
    finishModelSwitch,
  });
}

module.exports = Object.freeze({ createSwitchService });
