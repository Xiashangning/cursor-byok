// Adapts raw AgentClientMessage bytes to the extracted 3.27 serveRun generator.
// serveRun remains the only dispatcher for Exec/KV/interaction/actions; this
// service owns session admission, per-turn context, and turn settlement.
"use strict";

const { CompletionReceipts } = require("./completion_receipts.cjs");
const { randomUUID } = require("node:crypto");
const { isDeepStrictEqual } = require("node:util");
const { BoundedQueue, protocolError, bridgeError, connectFailure } = require("./protocol.cjs");

function messageCase(message) {
  return message?.message?.case || "none";
}

function nestedMessageCase(message) {
  return message?.message?.value?.message?.case || "none";
}

function assertCodecs(codecs) {
  for (const name of ["AgentClientMessage", "AgentServerMessage"]) {
    if (!codecs || typeof codecs[name]?.fromBinary !== "function" || typeof codecs[name]?.prototype?.toBinary !== "function") {
      throw new TypeError(`createRunService requires the real ${name} codec`);
    }
  }
}

function contextFromFrame(frame) {
  return {
    lifecycleId: frame.lifecycle_id,
    sessionId: frame.session_id,
    modelSelection: frame.model_selection,
    modelConfigFingerprint: frame.model_config_fingerprint,
    conversationIdentity: {
      subagentKind: frame.conversation_identity?.subagent_kind ?? null,
      parentConversationId: frame.conversation_identity?.parent_conversation_id ?? null,
      parentToolCallId: frame.conversation_identity?.parent_tool_call_id ?? null,
      rootConversationId: frame.conversation_identity?.root_conversation_id ?? null,
    },
    workspaceOverride:
      frame.workspace_override === null || frame.workspace_override === undefined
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

function sameSessionContext(left, right) {
  if (!left || !right) return false;
  const stable = (context) => ({
    ...context,
    conversationIdentity: { ...context.conversationIdentity, parentToolCallId: null },
  });
  return isDeepStrictEqual(stable(left), stable(right));
}

function blobResolver(io, signal) {
  return {
    async getBlob(input) {
      if (signal?.aborted) return { status: "error", message: "blob request was cancelled" };
      try {
        const response = await io.request(
          "checkpoint_blob",
          { hash: input.hash, data_base64: "" },
          { expectedType: "checkpoint_blob", signal, timeout: { code: "checkpoint-blob-timeout", retry: "new-request" } },
        );
        if (signal?.aborted) return { status: "error", message: "blob request was cancelled" };
        if (response.hash !== input.hash) {
          return { status: "error", message: "blob response hash does not match the requested hash" };
        }
        return { status: "found", bytes: Buffer.from(response.data_base64, "base64") };
      } catch (error) {
        if (error.code === "checkpoint-blob-timeout") return { status: "timeout", message: error.message };
        if (error.code === "checkpoint-blob-missing" || error.code === "checkpoint-blob-unavailable") {
          return { status: error.code === "checkpoint-blob-missing" ? "not_found" : "error", message: error.message };
        }
        return { status: "error", message: error.message };
      }
    },
  };
}

function prepareFromRequest(request, frame, io, signal) {
  if (!request.conversationState) {
    throw protocolError("protocol-error", "run request has no conversation state");
  }
  const state = request.conversationState;
  const prefetchedBlobs = (request.preFetchedBlobs || []).map((blob) => ({
    hash: Buffer.from(blob.id).toString("hex"),
    bytes: Buffer.from(blob.value),
  }));
  return {
    sessionId: frame.session_id,
    requestId: frame.request_id,
    initialHistory: Buffer.from(state.toBinary()),
    prefetchedBlobs,
    blobResolver: blobResolver(io, signal),
    allowCreate: true,
    retryContext: "run",
    signal,
  };
}

function controlExecId(value) {
  const inner = value?.message?.value;
  return inner && Number.isInteger(inner.id) ? inner.id : null;
}

function execIdOf(message) {
  const kind = message?.message?.case;
  const value = message?.message?.value;
  if (kind === "execClientControlMessage") return controlExecId(value);
  return value && Number.isInteger(value.id) ? value.id : null;
}

function serverExecEvent(message) {
  const kind = message?.message?.case;
  const value = message?.message?.value;
  if (kind === "execServerMessage") {
    const id = execIdOf(message);
    return id === null ? null : { id, pending: true };
  }
  if (kind === "execServerControlMessage") {
    const inner = value?.message?.value;
    const id = inner && Number.isInteger(inner.id) ? inner.id : null;
    return id === null ? null : { id, pending: false };
  }
  return null;
}

function clientExecEvent(message) {
  const kind = message?.message?.case;
  const id = execIdOf(message);
  if (id === null) return null;
  if (kind === "execClientMessage") {
    return message.message.value.message?.case === "shellStream" ? { id, terminal: false } : { id, terminal: true };
  }
  if (kind === "execClientControlMessage") {
    const control = message.message.value.message?.case;
    return { id, terminal: control === "streamClose" || control === "throw" };
  }
  return null;
}

function thinkingDeltaText(message) {
  if (message?.message?.case !== "interactionUpdate") return null;
  const update = message.message.value?.message;
  if (update?.case !== "thinkingDelta") return null;
  return typeof update.value?.text === "string" ? update.value.text : "";
}

function adaptConversationActionForLocalRun(turn, action) {
  if (action?.case !== "injectContextAction") return;
  const injection = action.value;
  const previousRunId = injection?.expectedRunId;
  if (previousRunId === (turn.runRequest.runId ?? turn.requestId) && turn.officialTurnId) {
    injection.expectedRunId = turn.officialTurnId;
  }
}

// A turn binds the fresh serveRun resource accessor for its whole lifetime and
// releases it before the terminal frame. The host owns the lease record; the
// old request never captures the next turn's managers. The drain result stays
// on the active host turn so a later checkpoint barrier can require `drained`.
function leaseRunner(turn, inner) {
  return {
    async run(args) {
      if (!turn.session || typeof turn.host?.acquireTurnLease !== "function") {
        throw protocolError("protocol-error", "turn resources require a host lease provider");
      }
      const lease = await turn.host.acquireTurnLease({
        session: turn.session,
        requestId: turn.requestId,
        turnId: turn.turnId,
        accessor: args.resources,
        signal: args.ctx.signal,
        pendingExecIds: () => [...turn.pendingExec],
      });
      turn.resourceLease = lease;
      turn.hostTurn?.setLease(lease);
      let drainResult = null;
      try {
        return await inner.run({ ...args, resources: lease.resources });
      } finally {
        try {
          if (turn.cancelRequested && !turn.modelSwitchCancelled) {
            await lease.cancel({ code: turn.cancelReason || "user", message: "turn cancelled" });
          }
          drainResult = await lease.drain();
          turn.hostTurn?.setDrainResult(drainResult);
        } finally {
          await lease.release();
          turn.resourceLease = null;
        }
      }
    },
  };
}

// The production HostTurn stream is the only writer for server_message and
// turn_end. serveRun produces raw events; this single consumer serializes them
// to Rust in the same order and finishes only after the terminal is accepted.
async function forwardHostEvents(turn, io, events) {
  try {
    for await (const event of events) {
      if (event.type === "server_message") {
        await io.send("server_message", {
          request_id: event.requestId,
          session_id: turn.sessionId,
          turn_id: event.turnId,
          event_id: event.eventId,
          data_base64: Buffer.from(event.data).toString("base64"),
        });
      } else if (event.type === "turn_end") {
        await io.send("turn_end", {
          request_id: event.requestId,
          turn_id: event.turnId,
          event_id: event.eventId,
          status: event.settlement.status,
          usage: event.settlement.usage,
          error: event.settlement.error,
        });
      } else {
        throw protocolError("protocol-error", "HostTurn produced an unknown event");
      }
    }
  } catch (error) {
    turn.outputEvents.fail(error);
    turn.requests.close();
    if (!turn.signal.aborted) turn.controller.abort();
    throw error;
  }
}

function createRunService(options) {
  if (!options || typeof options.serveRun !== "function") {
    throw new TypeError("createRunService requires the real serveRun export");
  }
  const sessionMode = options.sessionHost !== undefined || options.host !== undefined;
  if (sessionMode) {
    if (!options.host || typeof options.host.openSession !== "function") {
      throw new TypeError("createRunService requires a session host with openSession");
    }
    if (typeof options.host.runTurn !== "function") {
      throw new TypeError("createRunService requires a session host with runTurn");
    }
    if (typeof options.host.subscribeExecEvents !== "function") {
      throw new TypeError("createRunService requires a session host Exec subscription");
    }
    if (typeof options.host.acquireTurnLease !== "function") {
      throw new TypeError("createRunService requires a session host with acquireTurnLease");
    }
    if (typeof options.runnerFor !== "function") {
      throw new TypeError("createRunService requires runnerFor(sessionId)");
    }
  } else if (!options.hostedSessionRunner || typeof options.hostedSessionRunner.run !== "function") {
    throw new TypeError("createRunService requires an explicit hostedSessionRunner");
  }
  if (typeof options.createContext !== "function") {
    throw new TypeError("createRunService requires the real runtime.createContext");
  }
  assertCodecs(options.codecs);
  const { serveRun, hostedSessionRunner, codecs, createContext } = options;
  const host = options.host;
  const getPrivacyMode = options.getPrivacyMode || (() => options.PrivacyMode?.UNSPECIFIED ?? 0);
  const logger = options.logger || ((line) => process.stderr.write(`${line}\n`));
  const maxQueueItems = options.maxQueueItems || 64;
  const maxQueueBytes = options.maxQueueBytes || 96 * 1024 * 1024;
  const queueTimeoutMs = options.queueTimeoutMs || 30_000;
  const closeTimeoutMs = options.closeTimeoutMs || 30_000;
  const turns = new Map();
  const sessionTurns = new Map();
  const sessionEventIds = new Map();
  const openedSessions = new Map();
  const opening = new Map();
  const settledTurnIds = new Set();
  const MAX_SETTLED_TURNS = 256;
  let closing = false;

  function rememberSettled(turnId) {
    settledTurnIds.add(turnId);
    if (settledTurnIds.size > MAX_SETTLED_TURNS) {
      settledTurnIds.delete(settledTurnIds.values().next().value);
    }
  }

  function nextEventId(sessionId) {
    const value = (sessionEventIds.get(sessionId) || 0) + 1;
    sessionEventIds.set(sessionId, value);
    return String(value);
  }

  function servicesFor(turn) {
    return {
      getPrivacyMode,
      log: (...args) => logger(args.map(String).join(" ")),
      context: turn.context,
      agentClient: {
        run(
          ctx,
          conversationState,
          action,
          modelDetails,
          listener,
          resources,
          blobStore,
          conversationActionManager,
          checkpointHandler,
          mcpTools,
          runOptions,
        ) {
          return turn.runner.run({
            ctx,
            request: turn.runRequest,
            conversationState,
            initialHistory: conversationState.toBinary(),
            action,
            modelDetails,
            listener,
            resources,
            blobStore,
            conversationActionManager,
            checkpointHandler,
            mcpTools,
            runOptions,
            onTurnId: (id) => { turn.officialTurnId = id; },
          });
        },
      },
    };
  }

  function contextFor(turn) {
    return { signal: turn.signal, requestHeader: new Headers() };
  }

  async function emitExecEvent(turn, direction, bytes) {
    await turn.host.publishExecEvent({
      lifecycleId: turn.lifecycleId,
      sessionId: turn.sessionId,
      requestId: turn.requestId,
      turnId: turn.turnId,
      eventId: nextEventId(turn.sessionId),
      direction,
      remote: turn.frame.workspace_override?.remote === true,
      data: Buffer.from(bytes),
    });
  }

  async function settle(turn, settlement) {
    if (turn.settledDone) return;
    turn.settledDone = true;
    turns.delete(turn.turnId);
    rememberSettled(turn.turnId);
    if (sessionTurns.get(turn.sessionId) === turn.turnId) sessionTurns.delete(turn.sessionId);
    turn.requests.close();
    await turn.execSubscription?.close();
    if (turn.inferenceRunId && options.onTurnIo) options.onTurnIo(turn.inferenceRunId, null);
    try {
      await turn.hostTurn?.settle(settlement);
    } catch (error) {
      logger(`host turn settlement failed: ${error.message}`);
    }
    turn.settled.resolve(settlement);
  }

  async function openTurnSession(frame, request, io, signal) {
    const existing = opening.get(frame.session_id);
    if (existing) return existing;
    const known = openedSessions.get(frame.session_id);
    const context = contextFromFrame(frame);
    if (known && !known.closed && sameSessionContext(known.context, context)) {
      const residentHistory = known.store.getConversationState().toBinary();
      if (Buffer.from(residentHistory).equals(Buffer.from(request.conversationState.toBinary()))) {
        const previousParentToolCallId = known.context.conversationIdentity?.parentToolCallId;
        const currentParentToolCallId = context.conversationIdentity?.parentToolCallId;
        if (
          previousParentToolCallId && currentParentToolCallId &&
          previousParentToolCallId !== currentParentToolCallId
        ) {
          options.host.recordSubagentStarted(context, frame.session_id);
          known.context = {
            ...known.context,
            conversationIdentity: {
              ...known.context.conversationIdentity,
              parentToolCallId: currentParentToolCallId,
            },
          };
        }
        logger(`session.continue session=${frame.session_id}`);
        return known;
      }
    }
    // Revert, client history changes, and model/context changes require the
    // existing validated storage replacement path. Equal checkpoints continue
    // the resident official session with a fresh per-turn resource lease.
    if (known) {
      logger(`session.replace session=${frame.session_id} reason=${sameSessionContext(known.context, context) ? "client-history" : "context"}`);
      await host.closeSession(known);
      openedSessions.delete(frame.session_id);
    }
    const promise = (async () => {
      const session = await host.openSession({
        prepare: prepareFromRequest(request, frame, io, signal),
        context,
      });
      openedSessions.set(frame.session_id, session);
      return session;
    })();
    const tracked = promise.finally(() => opening.delete(frame.session_id));
    opening.set(frame.session_id, tracked);
    return tracked;
  }

  async function pump(turn, io) {
    let settlement;
    try {
      const stream = serveRun(servicesFor(turn), turn.requests, contextFor(turn));
      for await (const message of stream) {
        if (!(message instanceof codecs.AgentServerMessage)) {
          throw protocolError("protocol-error", "serveRun yielded a non AgentServerMessage", { fatal: true });
        }
        const currentMessageCase = messageCase(message);
        const currentNestedCase = nestedMessageCase(message);
        if (
          turn.runRequest.action.action?.case === "summarizeAction" &&
          currentMessageCase === "interactionUpdate" &&
          currentNestedCase === "turnEnded"
        ) {
          // Cursor hands its queued prompt to the current stream on turnEnded.
          // A manual summary settles its stream after committing the checkpoint.
          continue;
        }
        const thinkingText = thinkingDeltaText(message);
        if (thinkingText !== null) {
          if (thinkingText.length === 0) {
            continue;
          }
          turn.thinkingPhaseHasText = true;
        }
        if (currentMessageCase === "interactionUpdate" && currentNestedCase === "thinkingCompleted") {
          if (!turn.thinkingPhaseHasText) {
            continue;
          }
          turn.thinkingPhaseHasText = false;
        }
        turn.receipts?.observe(message.message);
        const bytes = message.toBinary();
        const exec = serverExecEvent(message);
        if (exec) {
          if (exec.pending) turn.pendingExec.add(exec.id);
          await emitExecEvent(turn, "to_client", bytes);
        }
        const event = {
          type: "server_message",
          requestId: turn.requestId,
          turnId: turn.turnId,
          eventId: nextEventId(turn.sessionId),
          data: Buffer.from(bytes),
        };
        if (turn.outputEvents) {
          await turn.outputEvents.push(event, bytes.length);
        } else {
          await io.send("server_message", {
            request_id: event.requestId,
            session_id: turn.sessionId,
            turn_id: event.turnId,
            event_id: event.eventId,
            data_base64: event.data.toString("base64"),
          });
        }
      }
      settlement = {
        status: turn.signal.aborted || turn.cancelRequested === true ? "cancelled" : "completed",
        requestId: turn.requestId,
        turnId: turn.turnId,
        usage: null,
        error: turn.signal.aborted || turn.cancelRequested === true
          ? bridgeError("request-cancelled", "turn cancelled", "never")
          : null,
      };
    } catch (error) {
      const cancelled = turn.signal.aborted || turn.cancelRequested === true;
      const failureInfo = connectFailure(error);
      const message = failureInfo.message;
      const failureCode = failureInfo.code === "protocol-error" && message.includes("provider error:")
        ? "unavailable"
        : failureInfo.code;
      const failure = cancelled
        ? protocolError("request-cancelled", "turn cancelled")
        : protocolError(failureCode, message, { retry: failureInfo.retry, fatal: true });
      settlement = {
        status: cancelled ? "cancelled" : "error",
        requestId: turn.requestId,
        turnId: turn.turnId,
        usage: null,
        error: bridgeError(failure.code, failure.message, failure.retry, cancelled ? [] : failureInfo.details),
      };
    }
    if (sessionMode && turn.hostTurn?.settled) {
      const hostSettlement = await turn.hostTurn.settled;
      if (hostSettlement?.status === "error" || hostSettlement?.status === "cancelled") {
        const hostError = hostSettlement.error;
        const message = hostError instanceof Error ? hostError.message : String(hostError || "turn failed");
        const hostCancelled =
          hostSettlement.status === "cancelled" ||
          turn.signal.aborted ||
          turn.cancelRequested === true ||
          connectFailure(hostError).code === "canceled";
        const hostFailure = connectFailure(hostError);
        const code = hostFailure.code === "protocol-error" && message.includes("provider error:")
          ? "unavailable"
          : hostFailure.code;
        settlement = {
          ...settlement,
          status: hostCancelled ? "cancelled" : "error",
          error: hostCancelled
            ? bridgeError("request-cancelled", "turn cancelled", "never")
            : bridgeError(code, hostFailure.message, hostFailure.retry, hostFailure.details),
        };
      }
    }
    if (turn.cancelReason === "client-disconnected") {
      settlement.error = bridgeError("client-disconnected", turn.pendingExec.size
        ? "client disconnected; client-side tool completion was not confirmed"
        : "client disconnected", "never");
    }
    const terminal = {
      type: "turn_end",
      requestId: turn.requestId,
      turnId: turn.turnId,
      eventId: nextEventId(turn.sessionId),
      settlement,
    };
    try {
      if (turn.outputEvents) {
        await turn.outputEvents.push(terminal, 1);
        turn.outputEvents.finish();
        await turn.forwarded;
      } else {
        await io.send("turn_end", {
          request_id: terminal.requestId,
          turn_id: terminal.turnId,
          event_id: terminal.eventId,
          status: settlement.status,
          usage: settlement.usage,
          error: settlement.error,
        });
      }
    } catch (error) {
      io.fail?.(error);
    }
    await settle(turn, settlement);
  }

  return Object.freeze({
    async startTurn(frame, io) {
      if (closing) throw protocolError("shutdown-in-progress", "run service is closing");
      if (turns.has(frame.turn_id)) {
        throw protocolError("protocol-error", "turn id is already active");
      }
      const message = codecs.AgentClientMessage.fromBinary(Buffer.from(frame.data_base64, "base64"));
      if (message.message?.case !== "runRequest") {
        throw protocolError("protocol-error", "the first turn message must be a runRequest");
      }
      const runRequest = message.message.value;
      if (!runRequest.conversationState) {
        throw protocolError("protocol-error", "run request has no conversation state");
      }
      if (!runRequest.action) {
        throw protocolError("protocol-error", "run request has no action");
      }
      const previous = turns.get(sessionTurns.get(frame.session_id));
      if (previous && frame.switch_revision == null && !previous.modelSwitchCancelled) {
        await this.cancelRun(
          {
            request_id: previous.requestId,
            turn_id: previous.turnId,
            reason: { code: "lifecycle-ended", message: "turn superseded by a continuation" },
          },
          io,
        );
      }
      if (previous) {
        await previous.settled.promise;
      }
      if (sessionTurns.has(frame.session_id)) {
        throw protocolError("protocol-error", "session already has an active turn");
      }
      const queue = new BoundedQueue({
        maxItems: maxQueueItems,
        maxBytes: maxQueueBytes,
        timeoutMs: queueTimeoutMs,
      });
      const controller = new AbortController();
      const turn = {
        frame,
        requestId: frame.request_id,
        sessionId: frame.session_id,
        turnId: frame.turn_id,
        officialTurnId: null,
        lifecycleId: frame.lifecycle_id,
        inferenceRunId: null,
        context: createContext(),
        requests: queue,
        controller,
        signal: controller.signal,
        settled: Promise.withResolvers(),
        settledDone: false,
        runner: hostedSessionRunner,
        runRequest,
        host: options.host,
        session: null,
        hostTurn: null,
        resourceLease: null,
        outputEvents: sessionMode
          ? new BoundedQueue({
              maxItems: maxQueueItems,
              maxBytes: maxQueueBytes,
              timeoutMs: queueTimeoutMs,
            })
          : null,
        forwarded: null,
        pendingExec: new Set(),
        thinkingPhaseHasText: false,
        cancelRequested: false,
        cancelReason: null,
        modelSwitchCancelled: false,
      };
      if (sessionMode) {
        const session = await openTurnSession(frame, runRequest, io, controller.signal);
        if (!session) {
          throw protocolError("stale-request", "session is not open for the next turn");
        }
        turn.session = session;
        if (options.completionItems) {
          turn.receipts = new CompletionReceipts(options.completionItems, turn.sessionId, runRequest.conversationState);
          turn.receipts.prepare(runRequest.action.action);
        }
        const inner = options.runnerFor(frame.session_id, {
          requestId: turn.requestId,
          turnId: turn.turnId,
        });
        if (!inner) throw protocolError("stale-request", "session has no hosted runner");
        turn.hostTurn = await turn.host.runTurn({
          session,
          context: contextFromFrame(frame),
          requestId: turn.requestId,
          turnId: turn.turnId,
          rawRunRequest: message.toBinary(),
          switchRevision: frame.switch_revision ?? null,
          signal: turn.signal,
          events: turn.outputEvents,
          onModelSwitchCancel: () => {
            turn.cancelRequested = true;
            turn.cancelReason = "model-switch";
            turn.modelSwitchCancelled = true;
          },
        });
        turn.forwarded = forwardHostEvents(turn, io, turn.hostTurn.events);
        // The pump awaits the original promise below; this handler prevents an
        // early transport failure from becoming an unhandled rejection.
        turn.forwarded.catch(() => {});
        turn.execSubscription = turn.host.subscribeExecEvents(async (event) => {
          if (event.requestId !== turn.requestId || event.turnId !== turn.turnId) return;
          await io.send("exec_event", {
            request_id: event.requestId,
            session_id: event.sessionId,
            turn_id: event.turnId,
            event_id: event.eventId,
            direction: event.direction,
            data_base64: Buffer.from(event.data).toString("base64"),
          });
        });
        turn.runner = leaseRunner(turn, inner);
        const inferenceRunId = randomUUID();
        const runContext = {
          run: {
            lifecycleId: frame.lifecycle_id,
            inferenceRunId,
            sessionId: frame.session_id,
            requestId: frame.request_id,
          },
          context: contextFromFrame(frame),
          generateImageEnabled: frame.generate_image_enabled,
          io,
        };
        turn.inferenceRunId = inferenceRunId;
        if (options.onTurnIo) options.onTurnIo(inferenceRunId, io);
        turns.set(turn.turnId, turn);
        sessionTurns.set(turn.sessionId, turn.turnId);
        const bytes = message.toBinary();
        await queue.push(message, bytes.length);
        if (options.runInTurnContext) {
          options.runInTurnContext(runContext, () => {
            void pump(turn, io);
            return Promise.resolve();
          });
        } else {
          void pump(turn, io);
        }
        return { turnId: turn.turnId, settled: turn.settled.promise };
      }
      turns.set(turn.turnId, turn);
      sessionTurns.set(turn.sessionId, turn.turnId);
      const bytes = message.toBinary();
      await queue.push(message, bytes.length);
      void pump(turn, io);
      return { turnId: turn.turnId, settled: turn.settled.promise };
    },

    async pushClientMessage(frame, io) {
      let decodedMessage = null;
      try {
        decodedMessage = codecs.AgentClientMessage.fromBinary(Buffer.from(frame.data_base64, "base64"));
      } catch {
        // Preserve the normal decode error at the forwarding boundary.
      }
      if (settledTurnIds.has(frame.turn_id)) {
        if (
          decodedMessage?.message?.case === "conversationAction" &&
          decodedMessage.message.value.action?.case === "cancelSubagentAction" &&
          typeof options.host?.interruptSessionTree === "function"
        ) {
          const target = decodedMessage.message.value.action.value.subagentId;
          await options.host.interruptSessionTree(target, {
            code: "user",
            message: "subagent tree cancelled after parent settlement",
          });
        }
        return;
      }
      const turn = turns.get(frame.turn_id);
      if (!turn || turn.requestId !== frame.request_id || turn.sessionId !== frame.session_id) {
        throw protocolError("stale-request", "client_message does not belong to an active turn");
      }
      const message = decodedMessage || codecs.AgentClientMessage.fromBinary(Buffer.from(frame.data_base64, "base64"));
      if (!message.message) {
        throw protocolError("protocol-error", "empty AgentClientMessage");
      }
      if (
        message.message.case === "conversationAction" &&
        message.message.value.action?.case === "cancelSubagentAction"
      ) {
        const target = message.message.value.action.value.subagentId;
        if (typeof options.host?.interruptSessionTree === "function") {
          await options.host.interruptSessionTree(target, {
            code: "user",
            message: "subagent tree cancelled",
          });
        }
      }
      if (message.message.case === "conversationAction") {
        turn.receipts?.prepare(message.message.value.action);
        adaptConversationActionForLocalRun(turn, message.message.value.action);
        turn.host?.observeConversationAction?.(turn.sessionId, turn.officialTurnId, message.message.value);
      }
      if (message.message.case === "runRequest") {
        logger("second runRequest on one stream ignored");
        return;
      }
      const exec = clientExecEvent(message);
      if (exec) {
        if (exec.terminal) turn.pendingExec.delete(exec.id);
        await emitExecEvent(turn, "from_client", message.toBinary());
      }
      if (
        message.message.case === "conversationAction" &&
        message.message.value.action?.case === "cancelAction"
      ) {
        turn.cancelRequested = true;
        turn.cancelReason = message.message.value.action.value.reason || "user";
        try {
          if (turn.cancelReason === "client-disconnected") {
            await turn.host?.cancelTurnShells?.(turn.sessionId, turn.turnId);
          } else if (turn.frame.conversation_identity?.parent_conversation_id) {
            await turn.host?.cancelBackgroundWork?.(turn.sessionId);
          }
        } catch (error) {
          logger(`background work cancellation failed for ${turn.sessionId}: ${error.message}`);
        }
      }
      const bytes = message.toBinary();
      await turn.requests.push(message, bytes.length);
    },

    async cancelRun(frame, io) {
      if (frame.reason?.code === "model-switch") {
        throw protocolError("protocol-error", "model switch must use finish_model_switch");
      }
      if (settledTurnIds.has(frame.turn_id)) {
        return;
      }
      const turn = turns.get(frame.turn_id);
      if (!turn || turn.requestId !== frame.request_id) {
        return;
      }
      if (["shutdown", "client-disconnected"].includes(frame.reason?.code)) {
        const cancel = new codecs.AgentClientMessage({ message: {
          case: "conversationAction", value: { action: {
            case: "cancelAction", value: { reason: frame.reason.code },
          } },
        } });
        await this.pushClientMessage({
          request_id: turn.requestId, session_id: turn.sessionId, turn_id: turn.turnId,
          data_base64: Buffer.from(cancel.toBinary()).toString("base64"),
        }, io);
        if (frame.reason.code === "client-disconnected") {
          await turn.resourceLease?.cancel(frame.reason);
          turn.requests.finish();
        }
        return;
      }
      if (!turn.cancelRequested) {
        turn.cancelRequested = true;
        turn.cancelReason = frame.reason?.code || "user";
      }
      if (!turn.signal.aborted) turn.controller.abort();
    },

    async close(reason = { code: "shutdown", message: "run service closing" }) {
      closing = true;
      const active = [...turns.values()];
      if (active.length === 0) return;
      for (const turn of active) {
        turn.cancelRequested = true;
        turn.cancelReason = reason.code || "shutdown";
        if (!turn.signal.aborted) turn.controller.abort();
        turn.requests.close();
      }
      const deadline = new Promise((_resolve, reject) => {
        const timer = setTimeout(
          () => reject(protocolError("protocol-error", "turns did not settle during close", { fatal: true })),
          closeTimeoutMs,
        );
        timer.unref?.();
      });
      await Promise.race([Promise.all(active.map((turn) => turn.settled.promise)), deadline]);
    },
  });
}

module.exports = Object.freeze({ createRunService });
