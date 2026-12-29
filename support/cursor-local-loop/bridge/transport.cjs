// Host RPC and barrier facade over the HostTurn lifecycle owner.
"use strict";

const { protocolError, bridgeError } = require("./protocol.cjs");
const { contextFromFrame } = require("./turn.cjs");

function createTransportApplication(options) {
  const turns = options?.turns;
  if (!turns || typeof turns !== "object") throw new TypeError("createTransportApplication requires turns");
  for (const method of ["openSession", "runTurn", "cancelTurn", "closeSession", "closeLifecycle", "assertLifecycleOpen"]) {
    if (typeof turns[method] !== "function") throw new TypeError(`turns.${method} must be a function`);
  }
  if (!options.barrier || typeof options.barrier.checkpointBarrier !== "function") {
    throw new TypeError("createTransportApplication requires an explicit checkpointBarrier provider");
  }
  if (!options.switches || typeof options.switches.finishModelSwitch !== "function") {
    throw new TypeError("createTransportApplication requires an explicit finishModelSwitch provider");
  }
  const { barrier, switches } = options;
  const barrierControllers = new Set();
  let lifecycleClosePromise = null;

  function barrierBlobResolver(io, retryContext, barrierSignal) {
    return {
      async getBlob(input) {
        const signals = [input.signal, barrierSignal].filter(Boolean);
        const signal = signals.length > 1 ? AbortSignal.any(signals) : signals[0];
        if (signal?.aborted) return { status: "error", message: "blob request was cancelled" };
        try {
          const response = await io.request(
            "checkpoint_blob",
            { hash: input.hash, data_base64: "" },
            {
              expectedType: "checkpoint_blob",
              signal,
              timeout: {
                code: "checkpoint-blob-timeout",
                retry: retryContext === "switch" ? "explicit-model" : "new-request",
              },
            },
          );
          if (signal?.aborted) return { status: "error", message: "blob request was cancelled" };
          if (response.hash !== input.hash) {
            return { status: "error", message: "blob response hash does not match the requested hash" };
          }
          return { status: "found", bytes: Buffer.from(response.data_base64, "base64") };
        } catch (error) {
          if (signal?.aborted) return { status: "error", message: "blob request was cancelled" };
          if (error.code === "checkpoint-blob-timeout") return { status: "timeout", message: error.message };
          return { status: "error", message: error.message };
        }
      },
    };
  }

  async function sendBarrierError(frame, io, error) {
    await io.send("checkpoint_result", {
      response_to: frame.correlation_id,
      request_id: frame.request_id,
      switch_id: frame.switch_id,
      switch_revision: frame.switch_revision,
      mode: frame.mode,
      session_id: null,
      last_event_id: null,
      error: bridgeError(error.code || "protocol-error", error.message, error.retry || "never"),
    });
  }

  async function sendBarrierSuccess(frame, io, mode, sessionId, snapshot) {
    await io.send("checkpoint_result", {
      response_to: frame.correlation_id,
      request_id: frame.request_id,
      switch_id: frame.switch_id,
      switch_revision: frame.switch_revision,
      mode,
      session_id: sessionId,
      last_event_id: snapshot.lastEventId ?? null,
      error: null,
      data_base64: Buffer.from(snapshot.history).toString("base64"),
    });
  }

  async function checkpointBarrier(frame, io) {
    turns.assertLifecycleOpen("start a checkpoint barrier");
    if (frame.mode === "export_latest") {
      const session = frame.session_id === null ? null : turns.get(frame.session_id);
      try {
        if (!session) throw protocolError("stale-request", "barrier target session is not open");
        const result = await barrier.checkpointBarrier({
          mode: "export_latest",
          session,
          switchId: frame.switch_id,
          switchRevision: frame.switch_revision,
          requestId: frame.request_id,
          turnId: frame.turn_id,
          io,
          frame,
        });
        if (result?.mode !== "export_latest" || !result.snapshot) {
          throw protocolError("protocol-error", "export_latest barrier returned an invalid result");
        }
        await sendBarrierSuccess(frame, io, "export_latest", session.sessionId, result.snapshot);
      } catch (error) {
        await sendBarrierError(frame, io, error);
      }
      return;
    }

    const retryContext = frame.retry_context || "switch";
    const controller = new AbortController();
    barrierControllers.add(controller);
    const open = {
      prepare: {
        sessionId: frame.session_id,
        requestId: frame.request_id,
        initialHistory: Buffer.from(frame.data_base64, "base64"),
        prefetchedBlobs: [],
        blobResolver: barrierBlobResolver(io, retryContext, controller.signal),
        allowCreate: frame.allow_create,
        retryContext,
        signal: controller.signal,
      },
      context: contextFromFrame(frame),
    };
    let opened = null;
    let keepController = false;
    const openSessionOnce = async () => {
      if (opened) throw protocolError("protocol-error", "reconcile barrier opened more than one session");
      opened = await turns.openSession(open);
      return opened;
    };
    try {
      const result = await barrier.checkpointBarrier({
        mode: "reconcile_client",
        open,
        openSession: openSessionOnce,
        switchId: frame.switch_id,
        switchRevision: frame.switch_revision,
        expectedCancellation: frame.expected_cancellation,
        io,
        frame,
      });
      if (controller.signal.aborted) {
        throw protocolError("request-cancelled", "reconcile barrier was cancelled");
      }
      if (result?.mode !== "reconcile_client") {
        throw protocolError("protocol-error", "reconcile barrier returned an invalid result");
      }
      if (result.error) {
        if (opened) await turns.closeSession(opened, { code: "lifecycle-ended", message: "reconcile failed" });
        await sendBarrierError(frame, io, result.error);
        return;
      }
      if (!opened || result.session !== opened || result.session.sessionId !== frame.session_id) {
        throw protocolError("protocol-error", "reconcile barrier must return the session it opened");
      }
      if (!result.snapshot) throw protocolError("protocol-error", "reconcile barrier returned no snapshot");
      keepController = !controller.signal.aborted;
      await sendBarrierSuccess(frame, io, "reconcile_client", result.session.sessionId, result.snapshot);
    } catch (error) {
      if (opened) {
        try {
          await turns.closeSession(opened, { code: "lifecycle-ended", message: "reconcile failed" });
        } catch {}
      }
      await sendBarrierError(frame, io, error);
    } finally {
      barrierControllers.delete(controller);
      if (!keepController) controller.abort();
    }
  }

  async function finishModelSwitch(frame, io) {
    if (frame.reason?.code !== "model-switch") {
      throw protocolError("protocol-error", "finish_model_switch requires reason model-switch");
    }
    turns.assertLifecycleOpen("finish a model switch");
    try {
      const completion = await switches.finishModelSwitch({ frame, io });
      await io.send("switch_model_result", {
        response_to: frame.correlation_id,
        switch_id: frame.switch_id,
        session_id: completion.session.sessionId,
        status: "equal",
        last_event_id: completion.checkpoint?.lastEventId ?? null,
        delivery: completion.delivery ?? null,
        error: null,
        ...(completion.checkpoint?.history === undefined
          ? {}
          : { data_base64: Buffer.from(completion.checkpoint.history).toString("base64") }),
      });
    } catch (error) {
      await io.send("switch_model_result", {
        response_to: frame.correlation_id,
        switch_id: frame.switch_id,
        session_id: null,
        status: "error",
        last_event_id: null,
        delivery: null,
        error: bridgeError(error.code || "switch-retry-required", error.message, error.retry || "explicit-model"),
      });
    }
  }

  function closeLifecycle(reason = { code: "shutdown", message: "host lifecycle closing" }) {
    if (!lifecycleClosePromise) {
      for (const controller of barrierControllers) controller.abort();
      barrierControllers.clear();
      lifecycleClosePromise = turns.closeLifecycle(reason);
    }
    return lifecycleClosePromise;
  }

  return Object.freeze({
    openSession: (input) => turns.openSession(input),
    activeTurn: (sessionId) => turns.activeTurn(sessionId),
    activeTurnCount: () => turns.activeTurnCount(),
    runTurn: (input) => turns.runTurn(input),
    cancelTurn: (identity, reason) => turns.cancelTurn(identity, reason),
    checkpointBarrier,
    finishModelSwitch,
    closeSession: (session, reason) => turns.closeSession(session, reason),
    closeLifecycle,
    subscribeExecEvents: (listener) => turns.subscribeExecEvents(listener),
    publishExecEvent: (event) => turns.publishExecEvent(event),
    acquireTurnLease: (input) => turns.acquireTurnLease(input),
    recordSubagentStarted: (context, childSessionId) => turns.recordSubagentStarted(context, childSessionId),
  });
}

module.exports = Object.freeze({ createTransportApplication });
