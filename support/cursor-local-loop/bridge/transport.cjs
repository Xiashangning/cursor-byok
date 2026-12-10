// Host orchestration contract: prepare/consume/create happen once, turns are
// serial per session, and checkpoint/switch frames go through explicit providers.
"use strict";

const { protocolError, bridgeError } = require("./protocol.cjs");
const { createResourceProvider } = require("../patches/resources.mjs");

const REQUIRED_SESSION_METHODS = [
  "createHostedSession",
  "runTurn",
  "cancelTurn",
  "closeSession",
];
const REQUIRED_STORAGE_METHODS = ["prepareSession", "consumePreparedSessionStore", "exportLatestCheckpoint", "closeSession"];
const MAX_SETTLED_TURNS = 256;

function assertMethods(name, value, methods) {
  if (!value || typeof value !== "object") throw new TypeError(`createTransportApplication requires ${name}`);
  for (const method of methods) {
    if (typeof value[method] !== "function") throw new TypeError(`${name}.${method} must be a function`);
  }
}

function assertSessionContext(session, context) {
  if (!session || typeof session !== "object") throw protocolError("protocol-error", "hosted session is missing");
  if (session.lifecycleId !== context.lifecycleId || session.sessionId !== context.sessionId) {
    throw protocolError("protocol-error", "session identity does not match the context");
  }
}

function createTransportApplication(options) {
  assertMethods("sessions", options?.sessions, REQUIRED_SESSION_METHODS);
  assertMethods("storage", options?.storage, REQUIRED_STORAGE_METHODS);
  if (!options.barrier || typeof options.barrier.checkpointBarrier !== "function") {
    throw new TypeError("createTransportApplication requires an explicit checkpointBarrier provider");
  }
  if (!options.switches || typeof options.switches.finishModelSwitch !== "function") {
    throw new TypeError("createTransportApplication requires an explicit finishModelSwitch provider");
  }
  const { sessions, storage, barrier, switches } = options;
  const openSessions = new Map();
  const openingSessions = new Map();
  const closedSessions = new WeakSet();
  const closingSessions = new WeakSet();
  const closingSessionsById = new Map();
  const closeProgress = new WeakMap();
  const activeTurns = new Map();
  const cancellingTurns = new Map();
  const settledTurns = new Map();
  const execSubscribers = new Set();
  const barrierControllers = new Set();
  const resources = createResourceProvider({
    drainTimeoutMs: options.resourceDrainTimeoutMs,
    assertOpen: () => assertLifecycleOpen("acquire turn resources"),
  });
  let lifecycleClosing = false;
  let lifecycleClosePromise = null;

  function assertLifecycleOpen(operation) {
    if (lifecycleClosing) {
      throw protocolError("shutdown-in-progress", `cannot ${operation} while the lifecycle is closing`);
    }
  }

  function rememberSettlement(turnId, settlement) {
    if (settledTurns.has(turnId)) return;
    settledTurns.set(turnId, settlement);
    if (settledTurns.size > MAX_SETTLED_TURNS) {
      settledTurns.delete(settledTurns.keys().next().value);
    }
  }

  function ownsTurn(record) {
    return activeTurns.get(record.session.sessionId) === record;
  }

  function releaseTurn(record) {
    if (ownsTurn(record)) activeTurns.delete(record.session.sessionId);
  }

  function settleTurn(record, settlement) {
    if (record.terminal) return;
    record.terminal = true;
    rememberSettlement(record.turnId, settlement);
    record.deferred.resolve(settlement);
    if (record.handedOff) releaseTurn(record);
  }

  async function openSession(input) {
    if (!input?.prepare || !input?.context) throw protocolError("protocol-error", "openSession requires prepare and context");
    assertLifecycleOpen("open a session");
    const { prepare, context } = input;
    if (typeof context.lifecycleId !== "string" || context.lifecycleId.length === 0) {
      throw protocolError("protocol-error", "openSession context has no lifecycle id");
    }
    if (prepare.sessionId !== context.sessionId) {
      throw protocolError("protocol-error", "prepare session id does not match the context");
    }
    const { sessionId } = prepare;
    if (openSessions.has(sessionId) || openingSessions.has(sessionId)) {
      throw protocolError("protocol-error", "session already has a live hosted session");
    }
    if (prepare.signal?.aborted) {
      throw protocolError("request-cancelled", "prepare was cancelled before consume");
    }
    const promise = openSessionInner(prepare, context);
    const tracked = promise.then(
      (session) => {
        openingSessions.delete(sessionId);
        return session;
      },
      (error) => {
        openingSessions.delete(sessionId);
        throw error;
      },
    );
    openingSessions.set(sessionId, tracked);
    return tracked;
  }

  async function openSessionInner(prepare, context) {
    const prepared = await storage.prepareSession(prepare);
    if (prepared.status === "error") {
      if (!prepared.error) throw protocolError("protocol-error", "error preparation has no bridge error");
      throw protocolError(prepared.error.code, prepared.error.message, { retry: prepared.error.retry });
    }
    const store = await storage.consumePreparedSessionStore(prepared);
    let session;
    try {
      session = await sessions.createHostedSession({ context, store });
    } catch (error) {
      throw protocolError("local-loop-unavailable", `createHostedSession failed: ${error.message}`, {
        retry: "new-request",
      });
    }
    openSessions.set(session.sessionId, session);
    return session;
  }

  async function runTurn(input) {
    assertLifecycleOpen("start a turn");
    if (!input?.session || !input?.context) {
      throw protocolError("protocol-error", "runTurn requires a hosted session and context");
    }
    assertSessionContext(input.session, input.context);
    if (closedSessions.has(input.session) || !openSessions.has(input.session.sessionId)) {
      throw protocolError("stale-request", "session is closed");
    }
    if (closingSessions.has(input.session)) {
      throw protocolError("stale-request", "session is closing");
    }
    if (activeTurns.has(input.session.sessionId)) {
      throw protocolError("protocol-error", "session already has an active turn");
    }
    if (typeof input.requestId !== "string" || typeof input.turnId !== "string") {
      throw protocolError("protocol-error", "runTurn requires request and turn ids");
    }
    if (!(input.rawRunRequest instanceof Uint8Array) || !input.signal) {
      throw protocolError("protocol-error", "runTurn requires raw request bytes and an AbortSignal");
    }
    const deferred = Promise.withResolvers();
    const record = {
      session: input.session,
      context: input.context,
      requestId: input.requestId,
      turnId: input.turnId,
      settled: deferred.promise,
      deferred,
      settlement: null,
      terminal: false,
      handedOff: false,
      lease: null,
      drainResult: null,
      onModelSwitchCancel:
        typeof input.onModelSwitchCancel === "function" ? input.onModelSwitchCancel : null,
    };
    activeTurns.set(input.session.sessionId, record);
    const turn = Object.freeze({
      events: input.events,
      settled: record.settled,
      setLease(lease) {
        if (record.terminal) throw protocolError("stale-request", "turn is already terminal");
        record.lease = lease;
      },
      setDrainResult(result) {
        record.drainResult = result;
      },
      async settle(settlement) {
        settleTurn(record, settlement);
        await sessions.cancelTurn(
          {
            sessionId: record.session.sessionId,
            requestId: record.requestId,
            turnId: record.turnId,
          },
          { code: "lifecycle-ended", message: "host turn settled" },
        );
      },
      async finishModelSwitch(input) {
        if (!input || typeof input.switchId !== "string" || !Number.isInteger(input.switchRevision)) {
          throw protocolError("protocol-error", "finishModelSwitch requires switch id and revision");
        }
        if (!input.sink || typeof input.sink.emitCheckpoint !== "function") {
          throw protocolError("protocol-error", "finishModelSwitch requires the old turn sink");
        }
        if (input.reason?.code !== "model-switch") {
          throw protocolError("protocol-error", "finishModelSwitch requires reason model-switch");
        }
        return switches.finishModelSwitch({
          frame: {
            switch_id: input.switchId,
            switch_revision: input.switchRevision,
            request_id: record.requestId,
            turn_id: record.turnId,
            correlation_id: input.correlationId,
            reason: input.reason,
          },
          io: input.io ?? null,
          activeTurns,
          openSessions,
          sink: input.sink,
          turn: record,
        });
      },
    });
    record.finishModelSwitch = turn.finishModelSwitch;
    let hostedTurn;
    try {
      hostedTurn = await sessions.runTurn(input);
      if (!hostedTurn?.settled || typeof hostedTurn.settled.then !== "function") {
        throw protocolError("protocol-error", "sessions.runTurn must return a HostTurn with settled");
      }
    } catch (error) {
      releaseTurn(record);
      throw error;
    }
    record.handedOff = true;
    hostedTurn.settled.then(
      (settlement) => settleTurn(record, settlement),
      (error) => settleTurn(record, {
        status: "error",
        requestId: record.requestId,
        turnId: record.turnId,
        usage: null,
        error: bridgeError("protocol-error", error.message, "never"),
      }),
    );
    if (record.terminal) releaseTurn(record);
    return Object.freeze({ ...turn, events: hostedTurn.events ?? input.events });
  }

  function activeTurn(sessionId) {
    return activeTurns.get(sessionId) ?? null;
  }

  function activeTurnCount() {
    return activeTurns.size;
  }

  async function cancelTurn(identity, reason) {
    if (!identity || !reason) throw protocolError("protocol-error", "cancelTurn requires identity and reason");
    if (reason.code === "model-switch") {
      throw protocolError("protocol-error", "model switch must use HostTurn.finishModelSwitch");
    }
    const existing = settledTurns.get(identity.turnId);
    if (existing) return Promise.resolve(existing);
    const record = activeTurns.get(identity.sessionId);
    if (
      !record ||
      record.turnId !== identity.turnId ||
      record.session.lifecycleId !== identity.lifecycleId
    ) {
      throw protocolError("stale-request", "cancelTurn target is not an active turn");
    }
    const pending = cancellingTurns.get(identity.turnId);
    if (pending) return pending;
    const promise = cancelTurnInner(record, identity, reason);
    const tracked = promise.then(
      (settlement) => {
        cancellingTurns.delete(identity.turnId);
        return settlement;
      },
      (error) => {
        cancellingTurns.delete(identity.turnId);
        throw error;
      },
    );
    cancellingTurns.set(identity.turnId, tracked);
    return tracked;
  }

  async function cancelTurnInner(record, identity, reason) {
    const settlement = await sessions.cancelTurn(identity, reason);
    settleTurn(record, settlement);
    return settlement;
  }

  function barrierContext(frame) {
    return {
      lifecycleId: frame.lifecycle_id,
      sessionId: frame.session_id,
      modelSelection: frame.model_selection,
      modelConfigFingerprint: frame.model_config_fingerprint,
      conversationIdentity: {
        subagentKind: frame.conversation_identity.subagent_kind,
        parentConversationId: frame.conversation_identity.parent_conversation_id,
        parentToolCallId: frame.conversation_identity.parent_tool_call_id,
        rootConversationId: frame.conversation_identity.root_conversation_id ?? null,
      },
      workspaceOverride:
        frame.workspace_override === null
          ? null
          : {
              repoRoot: frame.workspace_override.repo_root,
              worktreePath: frame.workspace_override.worktree_path,
              branch: frame.workspace_override.branch,
              baseCommit: frame.workspace_override.base_commit,
              remote: frame.workspace_override.remote,
            },
    };
  }

  function barrierBlobResolver(io, retryContext, barrierSignal) {
    return {
      async getBlob(input) {
        const signals = [input.signal, barrierSignal].filter(Boolean);
        const signal = signals.length > 1 ? AbortSignal.any(signals) : signals[0];
        if (signal?.aborted) {
          return { status: "error", message: "blob request was cancelled" };
        }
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
          if (signal?.aborted) {
            return { status: "error", message: "blob request was cancelled" };
          }
          if (response.hash !== input.hash) {
            return { status: "error", message: "blob response hash does not match the requested hash" };
          }
          return { status: "found", bytes: Buffer.from(response.data_base64, "base64") };
        } catch (error) {
          if (signal?.aborted) {
            return { status: "error", message: "blob request was cancelled" };
          }
          if (error.code === "checkpoint-blob-timeout") {
            return { status: "timeout", message: error.message };
          }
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

  async function checkpointBarrier(frame, io) {
    assertLifecycleOpen("start a checkpoint barrier");
    if (frame.mode === "export_latest") {
      const session = frame.session_id === null ? null : openSessions.get(frame.session_id);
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
        await io.send("checkpoint_result", {
          response_to: frame.correlation_id,
          request_id: frame.request_id,
          switch_id: frame.switch_id,
          switch_revision: frame.switch_revision,
          mode: "export_latest",
          session_id: session.sessionId,
          last_event_id: result.snapshot.lastEventId ?? null,
          error: null,
          data_base64: Buffer.from(result.snapshot.history).toString("base64"),
        });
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
      context: barrierContext(frame),
    };
    let opened = null;
    let keepController = false;
    const openSessionOnce = async () => {
      if (opened) throw protocolError("protocol-error", "reconcile barrier opened more than one session");
      opened = await openSession(open);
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
        if (opened) await closeSession(opened, { code: "lifecycle-ended", message: "reconcile failed" });
        await sendBarrierError(frame, io, result.error);
        return;
      }
      if (!opened || result.session !== opened || result.session.sessionId !== frame.session_id) {
        throw protocolError("protocol-error", "reconcile barrier must return the session it opened");
      }
      if (!result.snapshot) throw protocolError("protocol-error", "reconcile barrier returned no snapshot");
      keepController = !controller.signal.aborted;
      await io.send("checkpoint_result", {
        response_to: frame.correlation_id,
        request_id: frame.request_id,
        switch_id: frame.switch_id,
        switch_revision: frame.switch_revision,
        mode: "reconcile_client",
        session_id: result.session.sessionId,
        last_event_id: result.snapshot.lastEventId ?? null,
        error: null,
        data_base64: Buffer.from(result.snapshot.history).toString("base64"),
      });
    } catch (error) {
      if (opened && !closedSessions.has(opened)) {
        try {
          await closeSession(opened, { code: "lifecycle-ended", message: "reconcile failed" });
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
    assertLifecycleOpen("finish a model switch");
    try {
      const completion = await switches.finishModelSwitch({ frame, io, activeTurns, openSessions });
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

  function closeSession(session, reason = { code: "shutdown", message: "host session closing" }) {
    if (!session || typeof session.sessionId !== "string") {
      throw protocolError("protocol-error", "closeSession requires a hosted session");
    }
    if (closedSessions.has(session)) return Promise.resolve();
    const { sessionId } = session;
    const existing = closingSessionsById.get(sessionId);
    if (existing) return existing;
    closingSessions.add(session);
    const promise = closeSessionInner(session, reason);
    const tracked = promise.then(
      () => {
        closingSessionsById.delete(sessionId);
      },
      (error) => {
        closingSessionsById.delete(sessionId);
        throw error;
      },
    );
    closingSessionsById.set(sessionId, tracked);
    return tracked;
  }

  async function closeSessionInner(session, reason) {
    const { sessionId } = session;
    const progress = closeProgress.get(session) || { hosted: false, storage: false };
    closeProgress.set(session, progress);
    const active = activeTurns.get(sessionId);
    if (active && active.session === session) {
      try {
        await cancelTurn(
          { lifecycleId: session.lifecycleId, sessionId, requestId: active.requestId, turnId: active.turnId },
          reason,
        );
      } catch (error) {
        if (error.code !== "stale-request") throw error;
      }
    }
    let failure = null;
    if (!progress.hosted) {
      try {
        await sessions.closeSession(session);
        progress.hosted = true;
      } catch (error) {
        failure = error;
      }
    }
    if (!progress.storage) {
      try {
        await storage.closeSession(sessionId);
        progress.storage = true;
      } catch (error) {
        if (!failure) failure = error;
      }
    }
    if (failure) throw failure;
    await resources.releaseSession(sessionId, reason);
    if (activeTurns.get(sessionId)?.session === session) activeTurns.delete(sessionId);
    openSessions.delete(sessionId);
    closedSessions.add(session);
    closingSessions.delete(session);
    closeProgress.delete(session);
  }

  function closeLifecycle(reason = { code: "shutdown", message: "host lifecycle closing" }) {
    if (lifecycleClosePromise) return lifecycleClosePromise;
    lifecycleClosing = true;
    lifecycleClosePromise = (async () => {
      for (const subscription of [...execSubscribers]) await subscription.close();
      for (const controller of barrierControllers) controller.abort();
      barrierControllers.clear();
      await Promise.allSettled([...openingSessions.values()]);
      const failures = [];
      for (const session of [...openSessions.values()]) {
        try {
          await closeSession(session, reason);
        } catch (error) {
          failures.push(error);
        }
      }
      await resources.releaseAll(reason);
      if (typeof sessions.closeLifecycle === "function") {
        try {
          await sessions.closeLifecycle();
        } catch (error) {
          failures.push(error);
        }
      }
      if (typeof storage.closeLifecycle === "function") {
        try {
          await storage.closeLifecycle();
        } catch (error) {
          failures.push(error);
        }
      }
      if (failures.length > 0) throw failures[0];
    })();
    return lifecycleClosePromise;
  }

  function subscribeExecEvents(listener) {
    if (typeof listener !== "function") throw new TypeError("Exec listener must be a function");
    const subscription = {
      closed: false,
      listener,
      async close() {
        if (subscription.closed) return;
        subscription.closed = true;
        execSubscribers.delete(subscription);
      },
    };
    execSubscribers.add(subscription);
    return Object.freeze({
      get closed() {
        return subscription.closed;
      },
      close: subscription.close,
    });
  }

  async function publishExecEvent(event) {
    for (const subscription of [...execSubscribers]) {
      if (!subscription.closed) await subscription.listener(event);
    }
  }

  function acquireTurnLease(input) {
    return resources.acquireTurnLease(input);
  }

  return Object.freeze({
    openSession,
    activeTurn,
    activeTurnCount,
    runTurn,
    cancelTurn,
    checkpointBarrier,
    finishModelSwitch,
    closeSession,
    closeLifecycle,
    subscribeExecEvents,
    publishExecEvent,
    acquireTurnLease,
    recordSubagentStarted: (context, childSessionId) =>
      sessions.recordSubagentStarted(context, childSessionId),
  });
}

module.exports = Object.freeze({ createTransportApplication });