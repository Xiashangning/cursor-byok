// Official AgentHost session/turn registration for one Node lifecycle.
//
// The official host owns the session tree and turn queue. This module binds
// each independent Run's prepared store, resources, and serveRun action
// channel to that host: createSession carries the complete parent lineage,
// sendAction starts the registered turn, and the turn lifecycle settles the
// serveRun runner that produced it.
"use strict";

const { randomUUID } = require("node:crypto");
const { protocolError } = require("./protocol.cjs");
const { createSubagentRegistry } = require("./subagents.cjs");
const { createDesktopBridgeClient } = require("./desktop_bridge.cjs");
const { createBackgroundShellRegistry } = require("./background_shells.cjs");

function text(value) {
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : null;
}

function resolveParent(context, sessionId) {
  const identity = context?.conversationIdentity;
  if (!identity) return null;
  const parentSessionId = text(identity.parentConversationId);
  const parentToolCallId = text(identity.parentToolCallId);
  const explicitRoot = text(identity.rootConversationId);
  if (!parentSessionId && !parentToolCallId && !explicitRoot) return null;
  if (!parentSessionId || !parentToolCallId) {
    throw protocolError(
      "conversation-identity-incomplete",
      `child session ${sessionId} requires both parent conversation and parent tool call ids`,
      { retry: "never" },
    );
  }
  return { parentSessionId, parentToolCallId, explicitRoot };
}

function mergeRunOptions(base, official) {
  if (!base) return official;
  if (!official) return base;
  // `toRunOptions({generationUuid})` materializes every turn field with an
  // undefined value; undefined must not erase the seam options this Run
  // received from its runRequest.
  const defined = {};
  for (const [key, value] of Object.entries(official)) {
    if (value !== undefined) defined[key] = value;
  }
  const merged = { ...base, ...defined };
  if (base.onTtftBreakdown || official.onTtftBreakdown) {
    merged.onTtftBreakdown = (breakdown, attempt) => {
      base.onTtftBreakdown?.(breakdown, attempt);
      official.onTtftBreakdown?.(breakdown, attempt);
    };
  }
  if (base.onRetryStarting || official.onRetryStarting) {
    merged.onRetryStarting = async (attempt, info) => {
      await base.onRetryStarting?.(attempt, info);
      await official.onRetryStarting?.(attempt, info);
    };
  }
  return merged;
}

function createSessionService(options) {
  const { lifecycleId, adapter, runtime, log } = options || {};
  const desktopBridge = options?.desktopBridge ?? createDesktopBridgeClient();
  const backgroundShells = options?.backgroundShells ?? createBackgroundShellRegistry({
    codecs: {
      AgentClientMessage: runtime?.AgentClientMessage,
      AgentServerMessage: runtime?.AgentServerMessage,
    },
    log,
  });
  if (typeof lifecycleId !== "string" || lifecycleId.length === 0) {
    throw new TypeError("createSessionService requires a lifecycle id");
  }
  if (!adapter || typeof adapter !== "object") {
    throw new TypeError("createSessionService requires the real agent adapter");
  }
  for (const symbol of ["createAgentHost", "createContext", "createHostedSession", "createDefaultModelDetails"]) {
    if (typeof runtime?.[symbol] !== "function") {
      throw new TypeError(`createSessionService requires runtime.${symbol}`);
    }
  }
  const prepared = new Map();
  const turns = new Map();
  const registry = createSubagentRegistry();
  const live = new Map();
  let closing = false;

  const host = runtime.createAgentHost({
    surfaceOwnsBackgroundWakeups: true,
    createModelDetails: (modelId) => runtime.createDefaultModelDetails(modelId),
    createHostedSession: async (ctx, request, _sessionStore, callOptions) => {
      const descriptor = prepared.get(request.sessionId);
      if (!descriptor) {
        throw protocolError(
          "protocol-error",
          `official host session ${request.sessionId} has no prepared store`,
          { retry: "never" },
        );
      }
      return runtime.createHostedSession({
        ctx,
        request,
        sessionStore: descriptor.store,
        parent: callOptions?.parent,
        forkedFromSessionId: callOptions?.forkedFromSessionId,
        initialHistoryMode: callOptions?.initialHistoryMode,
        hostHooks: callOptions?.hostHooks,
        options: descriptor.options,
      });
    },
    dispose: async () => {},
  });

  function finishTurn(turnId) {
    const turn = turns.get(turnId);
    if (!turn || turn.finished) return;
    if (!turn.runStarted || !turn.runFinished) {
      turn.finishPending = true;
      return;
    }
    turn.finished = true;
    let status = "completed";
    if (turn.cancelRequested) status = "cancelled";
    else if (turn.outcome === "error") status = "error";
    turn.settled.resolve({ status, error: turn.error ?? null });
  }

  function installSession(session) {
    const originalRun = session.run;
    session.run = async (runArgs) => {
      const turn = turns.get(runArgs.turnId);
      if (!turn) return originalRun(runArgs);
      turn.runStarted = true;
      turn.runFinished = false;
      const runOptions = mergeRunOptions(turn.runOptions, runArgs.runOptions);
      const [runCtx, cancelRun] = runArgs.ctx.withCancel();
      turn.cancelRun = cancelRun;
      if (turn.cancelRequested) cancelRun("turn cancelled");
      try {
        const result = await originalRun({
          ...runArgs,
          ctx: runCtx,
          conversationActionManager: turn.conversationActionManager ?? runArgs.conversationActionManager,
          runOptions,
        });
        turn.outcome = "completed";
        return result;
      } catch (error) {
        turn.outcome = "error";
        turn.error = error;
        throw error;
      } finally {
        turn.runFinished = true;
        for (const injection of turn.receivedInjections.values()) {
          injection.finish(new Error("target_run_ended: child finished before accepting the steering message"));
        }
        if (turn.finishPending) finishTurn(runArgs.turnId);
      }
    };
    const originalFinish = session.finishTurnLifecycle.bind(session);
    session.finishTurnLifecycle = (turnId) => {
      try {
        originalFinish(turnId);
      } finally {
        finishTurn(turnId);
      }
    };
  }

  async function openSession({ context, store, options: hostedOptions }) {
    if (closing) throw protocolError("shutdown-in-progress", "lifecycle is closing");
    const sessionId = context?.sessionId;
    if (context?.lifecycleId !== lifecycleId) {
      throw protocolError("protocol-error", "session context belongs to another lifecycle");
    }
    if (live.has(sessionId) || prepared.has(sessionId)) {
      throw protocolError("protocol-error", "session already has a live hosted session");
    }
    if (!store || typeof store.getConversationState !== "function") {
      throw protocolError("protocol-error", "createHostedSession requires a prepared session store");
    }
    const parent = resolveParent(context, sessionId);
    const rootSessionId = registry.rootFor(sessionId, parent);
    prepared.set(sessionId, { store, options: hostedOptions });
    try {
      await host.createSession(
        runtime.createContext(),
        { sessionId },
        parent === null ? undefined : {
          parent: {
            parentSessionId: parent.parentSessionId,
            parentToolCallId: parent.parentToolCallId,
            rootSessionId,
          },
        },
      );
    } finally {
      prepared.delete(sessionId);
    }
    const session = host.getSession(sessionId);
    installSession(session);
    try {
      registry.register(sessionId, parent, rootSessionId);
    } catch (error) {
      await host.unloadSession(sessionId);
      throw error;
    }
    live.set(sessionId, session);
    return session;
  }

  function registerTurnContext(context) {
    const parent = resolveParent(context, context.sessionId);
    registry.register(context.sessionId, parent, registry.rootFor(context.sessionId, parent));
  }

  function recordSubagentStarted(context, childSessionId) {
    const parentSessionId = text(context?.conversationIdentity?.parentConversationId);
    const parentToolCallId = text(context?.conversationIdentity?.parentToolCallId);
    if (!parentSessionId || !parentToolCallId) return false;
    const parent = live.get(parentSessionId);
    const rootSessionId = text(context?.conversationIdentity?.rootConversationId)
      ?? registry.get(parentSessionId)?.rootSessionId
      ?? parentSessionId;
    if (!parent?.events || typeof parent.events.appendSubagentStarted !== "function") return false;
    const turnId = parent.interactionListener.getActiveTurnId()?.trim() || "";
    parent.events.appendSubagentStarted({ turnId, parentToolCallId, childSessionId, rootSessionId });
    return true;
  }

  function get(sessionId) {
    return live.get(sessionId) ?? null;
  }

  async function sendTurn(input) {
    const sessionId = input?.sessionId;
    const session = get(sessionId);
    if (!session) throw protocolError("stale-request", "runTurn target session is not open");
    const officialTurnId = randomUUID();
    const settled = Promise.withResolvers();
    const turn = {
      sessionId,
      officialTurnId,
      runOptions: input.runOptions,
      conversationActionManager: input.conversationActionManager,
      outcome: null,
      error: null,
      runStarted: false,
      runFinished: false,
      finishPending: false,
      cancelRequested: false,
      finished: false,
      settled,
      interrupting: null,
      sentInjections: new Map(),
      receivedInjections: new Map(),
      desktopSteer: null,
      steerDelivery: Promise.resolve(),
    };
    turns.set(officialTurnId, turn);
    const signal = input.signal;
    input.onTurnId?.(officialTurnId);
    const onAbort = () => {
      void interrupt(sessionId, officialTurnId, { code: "user", message: "turn cancelled" }).catch((error) => {
        log?.(`official turn interrupt failed: ${error.message}`);
      });
    };
    if (signal) {
      if (signal.aborted) onAbort();
      else signal.addEventListener("abort", onAbort, { once: true });
    }
    try {
      const result = await host.sendAction(input.ctx ?? runtime.createContext(), {
        sessionId,
        action: input.action,
        ...(input.modelDetails === undefined ? {} : { modelDetails: input.modelDetails }),
        turnOptions: { generationUuid: officialTurnId },
      });
      if (result?.turnId !== officialTurnId) {
        throw protocolError(
          "protocol-error",
          `official host did not start the requested turn ${officialTurnId}`,
          { retry: "never" },
        );
      }
      if (turn.cancelRequested) {
        turn.interrupting = null;
        await interrupt(sessionId, officialTurnId, { code: "user", message: "turn cancelled" });
      }
      return await settled.promise;
    } finally {
      signal?.removeEventListener("abort", onAbort);
      turns.delete(officialTurnId);
    }
  }

  async function interrupt(sessionId, officialTurnId, reason) {
    const turn = turns.get(officialTurnId);
    if (turn) turn.cancelRequested = true;
    if (turn?.interrupting) return turn.interrupting;
    // The official turn manager is not this Run's input channel; the serveRun
    // action manager is. Abort both so the agent loop stops cooperatively
    // instead of waiting for the official hard-cancel grace period.
    turn?.conversationActionManager?.abort?.(
      reason?.message || reason?.code || "turn cancelled",
    );
    turn?.cancelRun?.(reason?.message || reason?.code || "turn cancelled");
    const promise = (async () => {
      try {
        await host.interruptTurn(runtime.createContext(), {
          sessionId,
          turnId: officialTurnId,
          reason: reason?.message || reason?.code || "turn cancelled",
        });
      } catch (error) {
        if (!/Agent host session not found/i.test(error.message)) throw error;
      }
    })();
    if (turn) turn.interrupting = promise;
    return promise;
  }

  async function cancelBackgroundWork(sessionId) {
    const relation = registry.get(sessionId);
    if (!relation?.parentSessionId) return;
    await backgroundShells.cancelSubtree(registry.subtree(sessionId));
  }

  async function interruptSessionTree(target, reason) {
    const sessionId = registry.resolve(text(target));
    if (!sessionId) return { interrupted: false, sessionId: null };
    const subtree = registry.subtree(sessionId);
    const activeTurns = [...turns.values()].filter((turn) => subtree.has(turn.sessionId));
    const activeInterruption = Promise.all(activeTurns.map((turn) => interrupt(
      turn.sessionId,
      turn.officialTurnId,
      reason || { code: "user", message: "subagent tree cancelled" },
    )));
    const hostInterruption = host.interruptTurn(runtime.createContext(), {
      sessionId,
      sessionTree: true,
      reason: reason?.message || reason?.code || "subagent tree cancelled",
      initiatedBy: "user",
    });
    const shellInterruption = Promise.resolve().then(() => backgroundShells.cancelSubtree(subtree));
    const [activeResult, hostResult, shellResult] = await Promise.allSettled([
      activeInterruption,
      hostInterruption,
      shellInterruption,
    ]);
    if (activeResult.status === "rejected") throw activeResult.reason;
    if (hostResult.status === "rejected") throw hostResult.reason;
    if (shellResult.status === "rejected") throw shellResult.reason;
    const result = hostResult.value;
    return { interrupted: result?.interrupted === true || activeTurns.length > 0, sessionId };
  }

  function observeInjectionState(sessionId, update) {
    if (update?.message?.case !== "contextInjectionState") return;
    const value = update.message.value;
    for (const turn of turns.values()) {
      if (turn.sessionId !== sessionId) continue;
      const pending = turn.receivedInjections.get(value.injectionId);
      if (!pending) continue;
      const state = value.state?.state;
      if (state?.case === "queued" || state?.case === "delivered") {
        pending.finish(null, state.case);
      } else if (state?.case === "rejected") {
        pending.finish(new Error(`steer_rejected: ${state.value.reason}`));
      } else if (state?.case === "cancelled" || state?.case === "queuedForNextTurn") {
        pending.finish(new Error(`target_run_ended: ${state.case}`));
      }
    }
  }

  function observeConversationAction(sessionId, runId, action) {
    const target = turns.get(runId);
    const pending = target?.desktopSteer;
    const injection = action?.action?.case === "injectContextAction" ? action.action.value : null;
    const message = injection?.payload?.case === "userContext" ? injection.payload.value.userMessage : null;
    if (!pending || target.sessionId !== sessionId || injection?.expectedRunId !== runId ||
        !injection.injectionId || message?.text !== pending.desktopMessage) return;
    if (pending.injectionId && pending.injectionId !== injection.injectionId) return;
    pending.injectionId = injection.injectionId;
    message.sentByAgentId = pending.sourceSessionId;
    target.receivedInjections.delete(pending.deliveryId);
    target.receivedInjections.set(injection.injectionId, pending);
  }

  async function sendMessageToAgent(input) {
    const source = turns.get(input.sourceRunId);
    if (!source || source.sessionId !== input.sourceSessionId || source.runFinished || source.cancelRequested) {
      throw new Error("source_run_ended: the sending run is no longer active");
    }
    const targetId = text(input.agentId);
    if (!targetId || targetId === source.sessionId || !registry.subtree(source.sessionId).has(targetId)) {
      throw new Error("target_not_child: agent_id must identify a child of the sending agent");
    }
    const toolCallId = text(input.toolCallId);
    if (!toolCallId || typeof input.message !== "string" || !input.message.trim()) {
      throw new Error("invalid_steer: tool call id and message are required");
    }
    const previous = source.sentInjections.get(toolCallId);
    if (previous) {
      if (previous.agentId !== targetId || previous.message !== input.message) {
        throw new Error("steer_identity_conflict: one tool call cannot deliver different messages");
      }
      return previous.promise;
    }
    const target = [...turns.values()].find((turn) =>
      turn.sessionId === targetId && turn.runStarted && !turn.runFinished && !turn.cancelRequested &&
      turn.conversationActionManager && !turn.conversationActionManager.signal.aborted);
    if (!target) throw new Error("target_not_running: resume the completed child with Task/Subagent");
    if (input.signal?.aborted) throw new Error("source_run_ended: sending tool was cancelled");

    const deliveryId = `${source.officialTurnId}:${toolCallId}`;
    const admission = Promise.withResolvers();
    const deliveryController = new AbortController();
    let finished = false;
    let timeout;
    const onAbort = () => pending.finish(new Error("source_run_ended: sending tool was cancelled"));
    const pending = {
      agentId: targetId,
      message: input.message,
      desktopMessage: input.message,
      sourceSessionId: source.sessionId,
      deliveryId,
      injectionId: null,
      promise: admission.promise,
      finish(error, status) {
        if (finished) return;
        finished = true;
        clearTimeout(timeout);
        input.signal?.removeEventListener("abort", onAbort);
        target.receivedInjections.delete(deliveryId);
        if (pending.injectionId) target.receivedInjections.delete(pending.injectionId);
        if (target.desktopSteer === pending) target.desktopSteer = null;
        if (error) {
          deliveryController.abort();
          admission.reject(error);
        }
        else admission.resolve({ agent_id: targetId, injection_id: pending.injectionId, run_id: target.officialTurnId, status });
      },
    };
    source.sentInjections.set(toolCallId, pending);
    target.receivedInjections.set(deliveryId, pending);
    input.signal?.addEventListener("abort", onAbort, { once: true });
    const delivery = target.steerDelivery.then(async () => {
      if (finished) return;
      if (source.runFinished || source.cancelRequested || target.runFinished || target.cancelRequested) {
        throw new Error("target_run_ended: steering delivery no longer belongs to an active run");
      }
      target.desktopSteer = pending;
      timeout = setTimeout(() => pending.finish(new Error("steer_admission_timeout: Cursor did not steer the active child; check that new messages use Steer")), 10_000);
      timeout.unref?.();
      await desktopBridge.sendMessage({ agentId: targetId, message: pending.desktopMessage, signal: deliveryController.signal });
    });
    target.steerDelivery = admission.promise.catch(() => {});
    void delivery.catch((error) => pending.finish(error));
    return admission.promise;
  }

  async function unload(sessionId) {
    const session = live.get(sessionId);
    if (!session) return;
    try {
      await session.turnChain;
    } catch {
      // The turn already reported its own settlement.
    }
    await host.unloadSession(sessionId);
    live.delete(sessionId);
  }

  async function closeLifecycle() {
    if (closing) return;
    closing = true;
    for (const turn of turns.values()) {
      turn.cancelRequested = true;
      void interrupt(turn.sessionId, turn.officialTurnId, {
        code: "shutdown",
        message: "lifecycle closing",
      }).catch((error) => log?.(`official turn shutdown failed: ${error.message}`));
    }
    try {
      await host.dispose();
    } finally {
      try {
        await backgroundShells.cancelSubtree(registry.sessionIds());
      } catch (error) {
        log?.(`background shell lifecycle cleanup failed: ${error.message}`);
      }
      turns.clear();
      prepared.clear();
      live.clear();
      registry.clear();
    }
  }

  return Object.freeze({
    get,
    recordSubagentStarted,
    openSession,
    registerTurnContext,
    sendTurn,
    interrupt,
    cancelBackgroundWork,
    cancelTurnShells: (sessionId, turnId) => backgroundShells.cancelTurn(sessionId, turnId),
    interruptSessionTree,
    sendMessageToAgent,
    observeInjectionState,
    observeConversationAction,
    observeExecEvent: (event) => backgroundShells.observeExecEvent(event),
    unload,
    closeLifecycle,
  });
}

module.exports = Object.freeze({ createSessionService });
