// Single HostTurn lifecycle owner: hosted sessions, turn admission, per-turn
// resources, cancellation/drain, authoritative turn_end settlement, and close.
"use strict";

const { randomUUID } = require("node:crypto");
const { isDeepStrictEqual } = require("node:util");
const { CompletionReceipts } = require("./completion_receipts.cjs");
const { createSessionService } = require("./sessions.cjs");
const { createResourceProvider } = require("../patches/resources.mjs");
const { BoundedQueue, protocolError, bridgeError, connectFailure } = require("./protocol.cjs");

const MAX_SETTLED_TURNS = 256;
const MAX_EVENT_ID = 9007199254740991n;
const REQUIRED_SESSIONS_METHODS = ["createHostedSession", "runTurn", "cancelTurn", "closeSession"];

function boundedClose(promise, timeoutMs, message) {
  let timer = null;
  const timeout = new Promise((_resolve, reject) => {
    timer = setTimeout(
      () => reject(protocolError("protocol-error", message, { fatal: true })),
      timeoutMs,
    );
    timer.unref?.();
  });
  return Promise.race([promise, timeout]).finally(() => {
    if (timer) clearTimeout(timer);
  });
}

function assertSessionFacade(value) {
  if (!value || typeof value !== "object") throw new TypeError("turn owner requires a hosted session facade");
  for (const method of REQUIRED_SESSIONS_METHODS) {
    if (typeof value[method] !== "function") throw new TypeError(`sessions.${method} must be a function`);
  }
}

function normalizeAdmissionError(error) {
  if (error && typeof error.code === "string") {
    const message = typeof error.message === "string" ? error.message : String(error);
    return bridgeError(error.code, message, error.retry || "never", Array.isArray(error.details) ? error.details : []);
  }
  return bridgeError("protocol-error", error?.message ? String(error.message) : String(error), "never");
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

function raceInteractionQuery(promise, signal) {
  if (!signal) return promise;
  return new Promise((resolve, reject) => {
    let settled = false;
    const onAbort = () => {
      if (settled) return;
      settled = true;
      reject(protocolError("request-cancelled", "turn cancelled"));
    };
    if (signal.aborted) {
      onAbort();
      return;
    }
    signal.addEventListener("abort", onAbort, { once: true });
    promise.then(
      (value) => {
        if (settled) return;
        settled = true;
        signal.removeEventListener("abort", onAbort);
        resolve(value);
      },
      (error) => {
        if (settled) return;
        settled = true;
        signal.removeEventListener("abort", onAbort);
        reject(error);
      },
    );
  });
}

function settlementOfTurn(turn, status, error = null) {
  return {
    status,
    requestId: turn.requestId,
    turnId: turn.turnId,
    usage: null,
    error,
  };
}

function providerFailureCode(code, message) {
  return code === "protocol-error" && message.includes("provider error:") ? "unavailable" : code;
}

function sendTurnCancelAck(io, frame, status) {
  return io.send("turn_cancel_ack", {
    response_to: frame.correlation_id,
    request_id: frame.request_id,
    turn_id: frame.turn_id,
    status,
  });
}

function outcomeError(outcome) {
  if (outcome.status === "cancelled") {
    return bridgeError("request-cancelled", "turn cancelled", "never");
  }
  if (outcome.status !== "error") return null;
  const failure = connectFailure(outcome.error);
  return bridgeError(
    providerFailureCode(failure.code, failure.message),
    failure.message,
    failure.retry,
    failure.details,
  );
}

function cancellation(record, reason) {
  return settlementOfTurn(
    record.turn,
    "cancelled",
    bridgeError("request-cancelled", reason?.message || "turn cancelled", "never"),
  );
}

function normalizedCancelReason(reason) {
  switch (reason) {
    case "user":
    case "client-disconnected":
    case "model-switch":
    case "shutdown":
    case "superseded":
    case "lifecycle-ended":
    case "timeout":
      return reason;
    default:
      return "user";
  }
}

function markModelSwitchCancel(turn) {
  const previous = {
    cancelRequested: turn.cancelRequested,
    cancelReason: turn.cancelReason,
    modelSwitchCancelled: turn.modelSwitchCancelled,
  };
  turn.cancelRequested = true;
  turn.cancelReason = "model-switch";
  turn.modelSwitchCancelled = true;
  turn.rollbackModelSwitchCancel = () => {
    if (!turn.modelSwitchCancelled) return;
    turn.cancelRequested = previous.cancelRequested;
    turn.cancelReason = previous.cancelReason;
    turn.modelSwitchCancelled = previous.modelSwitchCancelled;
  };
}

function errorReason(error) {
  const failure = connectFailure(error);
  const message = failure.message || String(error);
  if (message.includes("provider error")) return "provider-failure";
  const code = String(failure.code ?? "");
  if (code.includes("protocol") || code.includes("checkpoint") || code.includes("ipc") ||
      code === "stale-request" || code === "request-id-in-use" || code === "switch-conflict" ||
      code === "switch-retry-required" || code === "frame-decode-error") {
    return "protocol-failure";
  }
  return "internal-error";
}

function createTurnOwner(options) {
  if (!options || typeof options !== "object") throw new TypeError("createTurnOwner requires options");
  const lifecycleId = options.lifecycleId;
  if (typeof lifecycleId !== "string" || lifecycleId.length === 0) {
    throw new TypeError("createTurnOwner requires a lifecycleId");
  }
  const runtime = options.runtime ?? require("../index.cjs");
  const log = options.log || ((line) => process.stderr.write(`[local-loop] ${line}\n`));
  const maxQueueItems = options.maxQueueItems || 64;
  const maxQueueBytes = options.maxQueueBytes || 96 * 1024 * 1024;
  const queueTimeoutMs = options.queueTimeoutMs || 30_000;
  const closeTimeoutMs = options.closeTimeoutMs || 30_000;
  const sessionMode = options.host !== undefined || options.sessions !== undefined ||
    options.adapter !== undefined || options.storage !== undefined || options.hostedSessionRunner === undefined;
  let completionItems = options.completionItems;

  // ---- hosted session host ----
  const sessions = new Map();
  let hostedSessions;
  let hostedRunnerFor = null;
  if (options.sessions !== undefined) {
    assertSessionFacade(options.sessions);
    hostedSessions = options.sessions;
  } else if (options.adapter !== undefined) {
    const official = createSessionService({
      lifecycleId,
      adapter: options.adapter,
      runtime,
      log,
      desktopBridge: options.desktopBridge,
      backgroundShells: options.backgroundShells,
    });
    const metadataStorage = options.storageDir === undefined ? null : new runtime.AgentHostStorage(options.storageDir);
    const metadataStore = metadataStorage?.openGlobalStore();
    completionItems ??= metadataStore?.items;
    const sessionRecords = metadataStore
      ? new runtime.DaemonSessionRecords(
          metadataStore,
          { hasNativeSession: (sessionId) => sessions.has(sessionId) },
          { warn: log },
        )
      : null;
    let hostedClosing = false;

    function settleSessionTurn(record, settlement) {
      const turn = record.turn;
      if (!turn || turn.done) return;
      turn.done = true;
      turn.settlement = settlement;
      turn.input.signal?.removeEventListener("abort", turn.onAbort);
      turn.settled.resolve(settlement);
    }

    async function stopHostedPending(record, reason) {
      if (record.active?.officialTurnId) {
        await official.interrupt(record.sessionId, record.active.officialTurnId, reason);
      } else if (record.active) {
        record.active.cancel?.(reason);
      } else {
        settleSessionTurn(record, cancellation(record, reason));
      }
    }

    function resourceDelegate(notify) {
      let current = null;
      const proxy = new Proxy(
        {},
        {
          get(_target, key) {
            if (!current) throw protocolError("stale-request", "turn resources are not bound");
            const value = current[key];
            return typeof value === "function" ? value.bind(current) : value;
          },
          set(_target, key, value) {
            if (!current) throw protocolError("stale-request", "turn resources are not bound");
            current[key] = value;
            return true;
          },
        },
      );
      return {
        proxy,
        bind(resources, identity) {
          current = resources;
          notify?.({ ...identity, accessor: resources, bound: true });
        },
        release(identity) {
          const previous = current;
          current = null;
          notify?.({ ...identity, accessor: previous, bound: false });
        },
      };
    }

    function persistWorkspaceMetadata(record, action) {
      if (!sessionRecords || action?.action?.case !== "userMessageAction") return;
      const env = action.action.value.requestContext?.env;
      const workspacePaths = env?.workspacePaths;
      if (!Array.isArray(workspacePaths) || workspacePaths.length === 0) return;
      const current = sessionRecords.readSessionExecConfigLenient(record.sessionId);
      sessionRecords.writeSessionExecConfig(record.sessionId, {
        ...current,
        workspacePaths: [...workspacePaths],
        projectDir: env.projectFolder || current?.projectDir || workspacePaths[0],
      });
    }

    function sessionRunnerFor(record, identity) {
      return {
        async run(args) {
          const pending = record.turn;
          const ownsPending =
            pending &&
            pending.requestId === identity.requestId &&
            pending.turnId === identity.turnId;
          try {
            if (hostedClosing || record.closed) {
              throw protocolError("shutdown-in-progress", "lifecycle is closing");
            }
            if (!ownsPending) {
              throw protocolError("stale-request", "hosted runner does not belong to the pending turn");
            }
            if (pending.done) return;
            if (record.active) throw protocolError("protocol-error", "session already has an active turn");
            if (!args?.checkpointHandler || typeof args.checkpointHandler.handleCheckpoint !== "function") {
              throw protocolError("protocol-error", "hosted runner requires a checkpoint handler");
            }
            if (!args.request?.conversationState || !(args.initialHistory instanceof Uint8Array)) {
              throw protocolError("protocol-error", "hosted runner requires the raw request and initial history bytes");
            }
            const requestHistory = Buffer.from(args.request.conversationState.toBinary());
            if (!requestHistory.equals(Buffer.from(args.initialHistory))) {
              throw protocolError("protocol-error", "hosted runner initial history does not match the raw request");
            }
            if (pending.input.signal?.aborted) {
              settleSessionTurn(record, cancellation(record, { message: "turn cancelled" }));
              return;
            }
            const [ctx, cancel] = args.ctx.withCancel();
            const active = {
              requestId: identity.requestId,
              turnId: identity.turnId,
              cancel,
              signal: ctx.signal,
              settled: pending.settled.promise,
              officialTurnId: null,
            };
            pending.cancel = cancel;
            let releaseBlobs = () => {};
            let settlement;
            let failure = null;
            let bound = false;
            try {
              record.active = active;
              record.listener = args.listener;
              if (record.listener && typeof record.listener.query === "function") {
                const originalQuery = record.listener.query.bind(record.listener);
                record.listener.query = (ctx, query) => raceInteractionQuery(originalQuery(ctx, query), ctx.signal);
              }
              record.checkpointHandler = args.checkpointHandler;
              record.resources.bind(args.resources, { requestId: identity.requestId, turnId: identity.turnId });
              bound = true;
              const sessionStore = record.blobs?.store ?? record.store;
              const blobStore = sessionStore.getBlobStore();
              if (record.blobs) releaseBlobs = record.blobs.bind(args.blobStore);
              if (pending.done) return;
              persistWorkspaceMetadata(record, args.request.action || args.action);
              const outcome = await official.sendTurn({
                ctx,
                sessionId: record.sessionId,
                action: args.action,
                modelDetails: args.modelDetails,
                conversationActionManager: args.conversationActionManager,
                runOptions: args.runOptions,
                signal: ctx.signal,
                onTurnId(turnId) {
                  active.officialTurnId = turnId;
                  args.onTurnId?.(turnId);
                },
              });
              settlement = settlementOfTurn(pending, outcome.status, outcomeError(outcome));
            } catch (error) {
              failure = error;
              const cancelled = ctx.signal.aborted;
              const info = connectFailure(error);
              settlement = settlementOfTurn(
                pending,
                cancelled ? "cancelled" : "error",
                cancelled
                  ? bridgeError("request-cancelled", "turn cancelled", "never")
                  : bridgeError(info.code, info.message, info.retry, info.details),
              );
            } finally {
              if (bound) {
                record.resources.release({ requestId: identity.requestId, turnId: identity.turnId });
              }
              releaseBlobs();
              record.listener = null;
              record.checkpointHandler = null;
              record.active = null;
              pending.cancel = null;
              settleSessionTurn(record, settlement);
            }
            if (failure) throw failure;
          } catch (error) {
            if (ownsPending && !pending.done) {
              const info = connectFailure(error);
              settleSessionTurn(
                record,
                settlementOfTurn(
                  pending,
                  "error",
                  bridgeError(info.code, info.message, info.retry, info.details),
                ),
              );
            }
            throw error;
          }
        },
      };
    }

    function registerSession({ context, store, resources, hosted, blobs }) {
      const record = {
        lifecycleId,
        sessionId: context.sessionId,
        context,
        store,
        blobs,
        hosted,
        events: hosted.events,
        resources,
        channel: null,
        turn: null,
        active: null,
        listener: null,
        checkpointHandler: null,
        closed: false,
      };
      const applyCheckpoint = hosted.applyCheckpoint;
      hosted.applyCheckpoint = async (ctx, checkpoint) => {
        await applyCheckpoint(ctx, checkpoint);
        if (record.checkpointHandler) await record.checkpointHandler.handleCheckpoint(ctx, checkpoint);
      };
      const sendUpdate = hosted.interactionListener.sendUpdate.bind(hosted.interactionListener);
      hosted.interactionListener.sendUpdate = async (ctx, update) => {
        official.observeInjectionState(record.sessionId, update);
        await sendUpdate(ctx, update);
        if (record.listener) await record.listener.sendUpdate(ctx, update);
      };
      hosted.interactionListener.query = (ctx, query) => {
        if (!record.listener) throw protocolError("stale-request", "interaction query has no active turn");
        return raceInteractionQuery(record.listener.query(ctx, query), record.active?.signal);
      };
      sessions.set(record.sessionId, record);
      return record;
    }

    hostedSessions = {
      async createHostedSession({ context, store }) {
        if (hostedClosing) throw protocolError("shutdown-in-progress", "lifecycle is closing");
        if (!context || context.lifecycleId !== lifecycleId) {
          throw protocolError("protocol-error", "session context belongs to another lifecycle");
        }
        if (sessions.has(context.sessionId)) {
          throw protocolError("protocol-error", "session already has a live hosted session");
        }
        if (!store || typeof store.getConversationState !== "function") {
          throw protocolError("protocol-error", "createHostedSession requires a prepared session store");
        }
        const resources = resourceDelegate((event) =>
          options.onResourceChange?.({ sessionId: context.sessionId, ...event }),
        );
        const durableStore = store;
        const useClientBlobStore = context.conversationIdentity?.subagentKind !== "best-of-n-runner";
        const blobs = useClientBlobStore ? require("./client_blobs.cjs").createClientBlobStore(durableStore) : null;
        const hosted = await official.openSession({
          context,
          store: blobs?.store ?? durableStore,
          options: {
            adapter: options.adapter,
            createResources: () => resources.proxy,
            disposeResources: async () => {},
          },
        });
        return registerSession({ context, store: durableStore, resources, hosted, blobs });
      },
      interruptSessionTree: (target, reason) => official.interruptSessionTree(target, reason),
      cancelBackgroundWork: (sessionId) => official.cancelBackgroundWork(sessionId),
      cancelTurnShells: (sessionId, turnId) => official.cancelTurnShells(sessionId, turnId),
      sendMessageToAgent: (input) => official.sendMessageToAgent(input),
      observeConversationAction: (sessionId, runId, action) => official.observeConversationAction(sessionId, runId, action),
      observeExecEvent: (event) => official.observeExecEvent(event),
      recordSubagentStarted: (context, childSessionId) => official.recordSubagentStarted(context, childSessionId),

      async runTurn(input) {
        const record = sessions.get(input?.session?.sessionId);
        if (!record || record !== input.session || record.closed) {
          throw protocolError("stale-request", "runTurn target session is not open");
        }
        if (hostedClosing) throw protocolError("shutdown-in-progress", "lifecycle is closing");
        if (record.turn && !record.turn.done) {
          throw protocolError("protocol-error", "session already has a pending or active turn");
        }
        official.registerTurnContext(input.context);
        const settled = Promise.withResolvers();
        const pending = {
          input,
          requestId: input.requestId,
          turnId: input.turnId,
          settled,
          settlement: null,
          done: false,
          cancel: null,
          onAbort: null,
        };
        pending.onAbort = () => {
          if (record.turn !== pending || pending.done) return;
          const reason = { code: "user", message: "turn cancelled" };
          if (record.active) record.active.cancel(reason);
          else settleSessionTurn(record, cancellation(record, reason));
        };
        record.turn = pending;
        input.signal?.addEventListener("abort", pending.onAbort, { once: true });
        if (input.signal?.aborted) pending.onAbort();
        return { events: input.events, settled: settled.promise };
      },

      async cancelTurn(identity, reason) {
        const record = sessions.get(identity.sessionId);
        const pending = record?.turn;
        if (!record || !pending || pending.requestId !== identity.requestId || pending.turnId !== identity.turnId) {
          throw protocolError("stale-request", "cancel target is not the active turn");
        }
        if (pending.done) return pending.settlement;
        await stopHostedPending(record, reason);
        return pending.settled.promise;
      },

      async closeSession(record) {
        if (!record || record.closed) return;
        const pending = record.turn;
        if (pending && !pending.done) {
          const reason = { code: "shutdown", message: "session closing" };
          await stopHostedPending(record, reason);
          await boundedClose(
            pending.settled.promise,
            closeTimeoutMs,
            "hosted session turn did not settle during close",
          );
        }
        await official.unload(record.sessionId);
        record.closed = true;
        sessions.delete(record.sessionId);
      },

      get: (sessionId) => sessions.get(sessionId) ?? null,
      lastEventId(sessionId) {
        const record = sessions.get(sessionId);
        if (!record || record.closed) return null;
        return record.events.getLastEventId().toString();
      },
      async cancelForModelSwitch(sessionId, turnId, switchId) {
        const record = sessions.get(sessionId);
        const active = record?.active;
        if (!record || !active || active.turnId !== turnId) {
          throw protocolError("stale-request", "model-switch target is not the active turn");
        }
        if (!active.officialTurnId) {
          throw protocolError("stale-request", "model-switch target has no registered official turn");
        }
        if (typeof switchId !== "string" || switchId.length === 0) {
          throw protocolError("protocol-error", "model switch id is required");
        }
        await official.interrupt(sessionId, active.officialTurnId, {
          code: "model-switch",
          message: `model-switch:${switchId}`,
        });
        await active.settled;
        return { status: "cancelled" };
      },
      async closeLifecycle() {
        hostedClosing = true;
        let failure = null;
        const pending = [...sessions.values()]
          .map((record) => record.turn)
          .filter((turn) => turn && !turn.done);
        try {
          for (const record of sessions.values()) {
            if (!record.turn || record.turn.done) continue;
            const reason = { code: "shutdown", message: "lifecycle closing" };
            await stopHostedPending(record, reason);
          }
          await boundedClose(
            Promise.all(pending.map((turn) => turn.settled.promise)),
            closeTimeoutMs,
            "hosted turns did not settle during lifecycle close",
          );
          for (const record of sessions.values()) record.closed = true;
          sessions.clear();
        } catch (error) {
          failure = error;
        }
        try {
          await official.closeLifecycle();
        } catch (error) {
          failure ??= error;
        } finally {
          metadataStore?.close();
        }
        if (failure) throw failure;
      },
    };
    hostedRunnerFor = (sessionId, identity) => {
      const record = sessions.get(sessionId);
      return record ? sessionRunnerFor(record, identity) : null;
    };
  } else {
    hostedSessions = {
      async createHostedSession({ context, store }) {
        return { lifecycleId: context.lifecycleId, sessionId: context.sessionId, store };
      },
      async runTurn(input) {
        return { events: input.events, settled: Promise.resolve(settlementOfTurn(input, "completed")) };
      },
      async cancelTurn(identity, reason) {
        return cancellation({ turn: identity }, reason);
      },
      async closeSession() {},
      get: () => null,
      lastEventId: () => null,
      async cancelForModelSwitch() { throw protocolError("stale-request", "model-switch target is not the active turn"); },
      async closeLifecycle() {},
    };
  }

  // ---- HostTurn lifecycle ownership (transport + run) ----
  const storage = options.storage ?? null;
  const openSessions = new Map();
  const openingSessions = new Map();
  const closedSessions = new WeakSet();
  const closingSessions = new WeakSet();
  const closingSessionsById = new Map();
  const closeProgress = new WeakMap();
  const activeTurns = new Map();
  const turnsById = new Map();
  const cancellingTurns = new Map();
  const settledTurns = new Map();
  const failedTurns = new Map();
  const openedTurnSessions = new Map();
  const openingTurnSessions = new Map();
  const adoptedSessions = new Map();
  const forwardedEventIds = new Map();
  const execSubscribers = new Set();
  const resources = createResourceProvider({
    drainTimeoutMs: options.resourceDrainTimeoutMs,
    assertOpen: () => assertLifecycleOpen("acquire turn resources"),
  });
  let lifecycleClosing = false;
  let lifecycleClosePromise = null;
  let turnsClosing = false;
  let turnsClosed = false;

  function assertLifecycleOpen(operation) {
    if (lifecycleClosing || turnsClosing) {
      throw protocolError("shutdown-in-progress", `cannot ${operation} while the lifecycle is closing`);
    }
  }

  function trackPending(pending, key, promise) {
    const tracked = promise.then(
      (value) => {
        pending.delete(key);
        return value;
      },
      (error) => {
        pending.delete(key);
        throw error;
      },
    );
    pending.set(key, tracked);
    return tracked;
  }

  function rememberSettlement(turnId, requestId, lifecycleId, sessionId, settlement) {
    if (settledTurns.has(turnId)) return;
    settledTurns.set(turnId, { requestId, lifecycleId, sessionId, settlement });
    if (settledTurns.size > MAX_SETTLED_TURNS) {
      settledTurns.delete(settledTurns.keys().next().value);
    }
  }

  function rememberFailedTerminal(turn) {
    failedTurns.set(turn.turnId, {
      requestId: turn.requestId,
      sessionId: turn.sessionId ?? turn.session?.sessionId ?? null,
    });
    if (failedTurns.size > MAX_SETTLED_TURNS) {
      failedTurns.delete(failedTurns.keys().next().value);
    }
  }

  function assignForwardedEventId(turn, event) {
    const raw = event.eventId;
    const candidate =
      typeof raw === "string" && /^[1-9][0-9]*$/.test(raw) ? BigInt(raw) : 0n;
    const forwarded = forwardedEventIds.get(turn.sessionId) ?? 0n;
    const id =
      candidate > forwarded && candidate <= MAX_EVENT_ID
        ? candidate
        : forwarded + 1n;
    if (id > MAX_EVENT_ID) {
      throw protocolError("protocol-error", "session event id space exhausted", { fatal: true });
    }
    forwardedEventIds.set(turn.sessionId, id);
    event.eventId = id.toString();
    if (event.settlement) event.settlement.eventId = event.eventId;
    return event.eventId;
  }

  function turnSessionKey(record) {
    return record.session?.sessionId ?? record.sessionId ?? null;
  }

  function ownsTurn(record) {
    const key = turnSessionKey(record);
    return key !== null && activeTurns.get(key) === record;
  }

  function releaseTurn(record) {
    const key = turnSessionKey(record);
    if (key !== null && activeTurns.get(key) === record) activeTurns.delete(key);
    if (turnsById.get(record.turnId) === record) turnsById.delete(record.turnId);
  }

  function settleTurn(record, settlement) {
    if (record.terminal) return;
    record.terminal = true;
    rememberSettlement(
      record.turnId,
      record.requestId,
      record.session?.lifecycleId ?? record.lifecycleId ?? null,
      record.session?.sessionId ?? record.sessionId ?? null,
      settlement,
    );
    record.deferred.resolve(settlement);
    if (record.handedOff) releaseTurn(record);
  }

  function turnIsSettled(turn) {
    return Boolean(turn.local ? turn.terminalSent : turn.terminal);
  }

  function activeTurnRecords() {
    return [...activeTurns.values()].filter((turn) => !turnIsSettled(turn));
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
      session = await hostedSessions.createHostedSession({ context, store });
    } catch (error) {
      throw protocolError("local-loop-unavailable", `createHostedSession failed: ${error.message}`, {
        retry: "new-request",
      });
    }
    openSessions.set(session.sessionId, session);
    return session;
  }

  async function openSession(input) {
    if (!input?.prepare || !input?.context) throw protocolError("protocol-error", "openSession requires prepare and context");
    assertLifecycleOpen("open a session");
    if (!storage) throw protocolError("protocol-error", "openSession requires host storage");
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
    if (prepare.signal?.aborted) throw protocolError("request-cancelled", "prepare was cancelled before consume");
    return trackPending(openingSessions, sessionId, openSessionInner(prepare, context));
  }

  function assertSessionContext(session, context) {
    if (!session || typeof session !== "object") throw protocolError("protocol-error", "hosted session is missing");
    if (session.lifecycleId !== context.lifecycleId || session.sessionId !== context.sessionId) {
      throw protocolError("protocol-error", "session identity does not match the context");
    }
  }

  function createHostedTurnRecord(input) {
    const deferred = Promise.withResolvers();
    const record = {
      session: input.session,
      lifecycleId: input.context?.lifecycleId ?? input.session?.lifecycleId ?? null,
      sessionId: input.session?.sessionId ?? null,
      context: input.context,
      requestId: input.requestId,
      turnId: input.turnId,
      switchRevision: input.switchRevision ?? null,
      rawRunRequest: input.rawRunRequest,
      signal: input.signal,
      events: input.events,
      settled: deferred.promise,
      deferred,
      settlement: null,
      terminal: false,
      handedOff: false,
      lease: null,
      drainResult: null,
      onModelSwitchCancel: typeof input.onModelSwitchCancel === "function" ? input.onModelSwitchCancel : null,
    };
    activeTurns.set(input.session.sessionId, record);
    turnsById.set(input.turnId, record);
    return record;
  }

  function lastEventId(sessionId) {
    return typeof hostedSessions.lastEventId === "function"
      ? hostedSessions.lastEventId(sessionId)
      : null;
  }

  function adoptSession(session) {
    if (!session || typeof session.sessionId !== "string") {
      throw protocolError("protocol-error", "adoptSession requires a hosted session");
    }
    adoptedSessions.set(session.sessionId, session);
  }

  function takeAdoptedSession(sessionId) {
    const session = adoptedSessions.get(sessionId);
    if (session) adoptedSessions.delete(sessionId);
    return session || null;
  }

  async function closeAdoptedSession(sessionId, reason = { code: "shutdown", message: "host session closing" }) {
    const session = adoptedSessions.get(sessionId);
    if (!session) return;
    await closeSession(session, reason);
    adoptedSessions.delete(sessionId);
  }

  async function finishModelSwitchSource(frame) {
    assertLifecycleOpen("finish a model switch");
    if (!frame || frame.reason?.code !== "model-switch") {
      throw protocolError("protocol-error", "finishModelSwitch requires reason model-switch");
    }
    const record = findActiveTurnForFrame(frame);
    if (!record) {
      throw protocolError("stale-request", "finishModelSwitch target is not the active turn");
    }
    if (!record.session || typeof record.session.sessionId !== "string") {
      throw protocolError("stale-request", "switch target session is not open");
    }
    if (typeof hostedSessions.cancelForModelSwitch !== "function") {
      throw protocolError("stale-request", "model-switch target is not the active turn");
    }
    const { session } = record;
    const before = lastEventId(session.sessionId);
    // Mark the source turn before native cancellation writes its checkpoint.
    record.onModelSwitchCancel?.();
    try {
      await hostedSessions.cancelForModelSwitch(session.sessionId, record.turnId, frame.switch_id);
    } catch (error) {
      record.rollbackModelSwitchCancel?.();
      throw error;
    }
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
    const after = lastEventId(session.sessionId);
    if (BigInt(after) <= BigInt(before)) {
      throw protocolError(
        "switch-retry-required",
        "the cancelled Local turn produced no new checkpoint update",
      );
    }
    return { session };
  }

  function turnHandle(record) {
    const handle = Object.freeze({
      events: record.events,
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
        if (typeof hostedSessions.cancelTurn === "function") {
          try {
            await hostedSessions.cancelTurn(
              { sessionId: record.session.sessionId, requestId: record.requestId, turnId: record.turnId },
              { code: "lifecycle-ended", message: "host turn settled" },
            );
          } catch {}
        }
      },
    });
    return handle;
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
    if (closingSessions.has(input.session)) throw protocolError("stale-request", "session is closing");
    if (activeTurns.has(input.session.sessionId)) {
      throw protocolError("protocol-error", "session already has an active turn");
    }
    if (typeof input.requestId !== "string" || typeof input.turnId !== "string") {
      throw protocolError("protocol-error", "runTurn requires request and turn ids");
    }
    if (!(input.rawRunRequest instanceof Uint8Array) || !input.signal) {
      throw protocolError("protocol-error", "runTurn requires raw request bytes and an AbortSignal");
    }
    const record = createHostedTurnRecord(input);
    record.local = false;
    let hostedTurn;
    try {
      hostedTurn = await hostedSessions.runTurn(input);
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
      (error) => settleTurn(record, settlementOfTurn(
        record,
        "error",
        bridgeError("protocol-error", error.message, "never"),
      )),
    );
    record.events = hostedTurn.events ?? input.events;
    if (record.terminal) releaseTurn(record);
    return turnHandle(record);
  }

  function activeTurn(sessionId) {
    return activeTurns.get(sessionId) ?? null;
  }

  function activeTurnCount() {
    return activeTurns.size;
  }

  function findActiveTurnForFrame(frame) {
    const record = turnsById.get(frame.turn_id);
    if (!record || record.requestId !== frame.request_id || !ownsTurn(record)) return null;
    return record;
  }

  async function cancelTurn(identity, reason) {
    if (!identity || !reason) throw protocolError("protocol-error", "cancelTurn requires identity and reason");
    if (reason.code === "model-switch") {
      throw protocolError("protocol-error", "model switch must use HostTurn.finishModelSwitch");
    }
    const existing = settledTurns.get(identity.turnId);
    if (existing) {
      if (
        existing.requestId !== identity.requestId ||
        (existing.lifecycleId !== null && existing.lifecycleId !== identity.lifecycleId) ||
        (existing.sessionId !== null && existing.sessionId !== identity.sessionId)
      ) {
        throw protocolError("stale-request", "cancel identity does not match the settled turn");
      }
      return Promise.resolve(existing.settlement);
    }
    const record = activeTurns.get(identity.sessionId);
    const targetLifecycleId =
      record?.session?.lifecycleId ?? record?.context?.lifecycleId ?? record?.lifecycleId ?? null;
    if (
      !record ||
      record.requestId !== identity.requestId ||
      record.turnId !== identity.turnId ||
      (targetLifecycleId !== null && targetLifecycleId !== identity.lifecycleId)
    ) {
      throw protocolError("stale-request", "cancelTurn target is not an active turn");
    }
    const pending = cancellingTurns.get(identity.turnId);
    if (pending) return pending;
    const promise = (async () => {
      if (record.local) {
        if (!record.cancelRequested && !record.requestsClosed) {
          await requestLocalCancel(record, reason.code || "shutdown", { ack: false });
        } else if (!record.signal.aborted) {
          record.controller.abort();
        }
        return await record.settled;
      }
      const settlement = await hostedSessions.cancelTurn(identity, reason);
      settleTurn(record, settlement);
      return settlement;
    })();
    const tracked = trackPending(cancellingTurns, identity.turnId, promise);
    return tracked;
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
    return trackPending(closingSessionsById, sessionId, promise);
  }

  async function closeSessionInner(session, reason) {
    const { sessionId } = session;
    const progress = closeProgress.get(session) || { hosted: false, storage: false };
    closeProgress.set(session, progress);
    const active = activeTurns.get(sessionId);
    if (active && active.session === session) {
      const cancelled = cancelTurn(
        { lifecycleId: session.lifecycleId, sessionId, requestId: active.requestId, turnId: active.turnId },
        reason,
      ).catch((error) => {
        if (error.code !== "stale-request") throw error;
      });
      await boundedClose(
        cancelled,
        closeTimeoutMs,
        "active turn did not settle during session close",
      );
    }
    let failure = null;
    if (!progress.hosted) {
      try {
        await hostedSessions.closeSession(session);
        progress.hosted = true;
      } catch (error) {
        failure = error;
      }
    }
    if (!progress.storage) {
      try {
        if (storage) await storage.closeSession(sessionId);
        progress.storage = true;
      } catch (error) {
        if (!failure) failure = error;
      }
    }
    if (failure) throw failure;
    await resources.releaseSession(sessionId, reason);
    const current = activeTurns.get(sessionId);
    if (current?.session === session) releaseTurn(current);
    openedTurnSessions.delete(sessionId);
    adoptedSessions.delete(sessionId);
    openSessions.delete(sessionId);
    closedSessions.add(session);
    closingSessions.delete(session);
    closeProgress.delete(session);
  }

  function closeLifecycle(reason = { code: "shutdown", message: "host lifecycle closing" }) {
    if (lifecycleClosePromise) return lifecycleClosePromise;
    lifecycleClosing = true;
    lifecycleClosePromise = (async () => {
      const failures = [];
      if (!turnsClosed) {
        try {
          await closeTurns(reason);
        } catch (error) {
          failures.push(error);
        }
      }
      for (const subscription of [...execSubscribers]) await subscription.close();
      await Promise.allSettled([...openingSessions.values()]);
      for (const session of [...openSessions.values()]) {
        try {
          await closeSession(session, reason);
        } catch (error) {
          failures.push(error);
        }
      }
      await resources.releaseAll(reason);
      if (typeof hostedSessions.closeLifecycle === "function") {
        try {
          await hostedSessions.closeLifecycle();
        } catch (error) {
          failures.push(error);
        }
      }
      if (storage && typeof storage.closeLifecycle === "function") {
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

  // ---- Local run admission and execution ----
  function makeOutputQueue() {
    return new BoundedQueue({ maxItems: maxQueueItems, maxBytes: maxQueueBytes, timeoutMs: queueTimeoutMs });
  }

  async function forwardTurnEvents(turn, events = turn.outputEvents) {
    const seenEvents = new WeakSet();
    const forwardEvent = async (event) => {
      if (event && typeof event === "object") {
        if (seenEvents.has(event)) return;
        seenEvents.add(event);
      }
      if (turn.terminalSent) {
        event.done?.resolve();
        return;
      }
      if (
        event.type === "turn_end" ||
        event.type === "server_message" ||
        event.type === "exec_event"
      ) {
        assignForwardedEventId(turn, event);
      }
      if (event.type === "turn_end") {
        const settlement = event.settlement;
        try {
          await turn.io.send("turn_end", {
            request_id: event.requestId,
            session_id: turn.sessionId,
            turn_id: event.turnId,
            event_id: event.eventId,
            outcome: settlement.outcome,
            reason: settlement.reason,
            drain: settlement.drain,
            usage: settlement.usage,
            error: settlement.error,
          });
          turn.terminalSent = true;
          event.done?.resolve();
        } catch (error) {
          event.done?.reject(error);
          throw Object.assign(error, { terminalWriteFailed: true });
        }
        return;
      }
      if (turn.forwardFailure) {
        event.done?.resolve();
        return;
      }
      try {
        if (event.type === "server_message") {
          await turn.io.send("server_message", {
            request_id: event.requestId,
            session_id: turn.sessionId,
            turn_id: event.turnId,
            event_id: event.eventId,
            data_base64: (Buffer.isBuffer(event.data) ? event.data : Buffer.from(event.data)).toString("base64"),
          });
        } else if (event.type === "exec_event") {
          await turn.io.send("exec_event", {
            request_id: event.requestId,
            session_id: event.sessionId ?? turn.sessionId,
            turn_id: event.turnId,
            event_id: event.eventId,
            direction: event.direction,
            data_base64: (Buffer.isBuffer(event.data) ? event.data : Buffer.from(event.data)).toString("base64"),
          });
        } else {
          turn.forwardFailure ??= protocolError("protocol-error", "HostTurn produced an unknown event");
          event.done?.reject(turn.forwardFailure);
          return;
        }
        event.done?.resolve();
      } catch (error) {
        turn.forwardFailure ??= error;
        event.done?.reject(error);
        if (!turn.signal.aborted) turn.controller.abort();
      }
    };
    const forwardStream = async (stream) => {
      for await (const event of stream) {
        await forwardEvent(event);
      }
    };
    try {
      if (events === turn.outputEvents) {
        await forwardStream(events);
      } else {
        const hostIterator = events[Symbol.asyncIterator]();
        let fallback = false;
        let pending = null;
        while (!fallback && !turn.terminalSent) {
          if (!pending) {
            pending = hostIterator.next();
            pending.catch(() => {});
          }
          let step;
          try {
            step = await Promise.race([
              pending.then((result) => ({ result })),
              turn.outputEvents.waitForData().then(() => ({ ready: true })),
            ]);
            if (step?.ready && !turn.terminalSent) {
              let timer = null;
              const grace = new Promise((resolve) => {
                timer = setTimeout(() => resolve({ grace: true }), 25);
                timer.unref?.();
              });
              try {
                const settled = await Promise.race([
                  pending.then((result) => ({ result })),
                  grace,
                ]);
                if (settled?.result) step = settled;
                else if (turn.outputEvents.length > 0 || !turn.outputEvents.accepting) {
                  fallback = true;
                  break;
                } else {
                  continue;
                }
              } finally {
                if (timer) clearTimeout(timer);
              }
            }
          } catch (error) {
            pending = null;
            turn.forwardFailure ??= error;
            break;
          }
          if (step?.result) {
            pending = null;
            if (step.result.done) break;
            await forwardEvent(step.result.value);
            continue;
          }
          if (step?.ready && (turn.outputEvents.length > 0 || !turn.outputEvents.accepting)) {
            fallback = true;
            break;
          }
        }
        if (fallback) {
          let hostPending = pending;
          let outputPending = null;
          try {
            while (!turn.terminalSent) {
              if (!outputPending) outputPending = turn.outputEvents.shift();
              const hostWait = hostPending
                ? hostPending.then((result) => ({ host: result }))
                : new Promise(() => {});
              const step = await Promise.race([
                hostWait,
                outputPending.then((value) => ({ value })),
              ]);
              if (step.host) {
                const hostDone = step.host.done;
                hostPending = null;
                if (!hostDone) await forwardEvent(step.host.value);
                if (turn.terminalSent) break;
                if (!hostDone) {
                  hostPending = hostIterator.next();
                  hostPending.catch(() => {});
                }
                continue;
              }
              outputPending = null;
              const event = step.value;
              if (event === null) break;
              await forwardEvent(event);
            }
          } finally {
            void Promise.resolve(hostIterator.return?.()).catch(() => {});
          }
        } else if (!turn.terminalSent) {
          await forwardStream(turn.outputEvents);
        }
      }
    } catch (error) {
      turn.forwardFailure ??= error;
      turn.outputEvents.fail(error);
      for (const pending of turn.pendingWrites) pending.reject(error);
      turn.pendingWrites.clear();
      turn.requests.close();
      if (!turn.signal.aborted) turn.controller.abort();
      turn.io.fail?.(error);
    }
  }

  function startForwarding(turn, events = turn.hostTurn?.events ?? turn.outputEvents) {
    if (!turn.forwardingStarted) {
      turn.forwardingStarted = true;
      turn.forwarded = forwardTurnEvents(turn, events);
      turn.forwarded.catch(() => {});
    }
    return turn.forwarded;
  }

  function enqueueTurnEvent(turn, event, size = 1, done = null) {
    return turn.outputEvents.push({ ...event, done }, size);
  }

  function emitServerMessage(turn, bytes) {
    const data = Buffer.from(bytes);
    return enqueueTurnEvent(turn, {
      type: "server_message",
      requestId: turn.requestId,
      turnId: turn.turnId,
      data,
    }, data.length);
  }

  function emitExecEvent(turn, direction, bytes) {
    const event = {
      lifecycleId: turn.lifecycleId,
      sessionId: turn.sessionId,
      requestId: turn.requestId,
      turnId: turn.turnId,
      direction,
      remote: turn.frame.workspace_override?.remote === true,
      data: Buffer.from(bytes),
    };
    return sessionHost.publishExecEvent ? sessionHost.publishExecEvent(event) : Promise.resolve();
  }

  function installExecSubscription(turn) {
    if (typeof sessionHost.subscribeExecEvents !== "function") return null;
    return sessionHost.subscribeExecEvents(async (event) => {
      if (event.requestId !== turn.requestId || event.turnId !== turn.turnId) return;
      if (turn.finalized || turn.terminalSent) return;
      const done = Promise.withResolvers();
      done.promise.catch(() => {});
      turn.pendingWrites.add(done);
      const data = event.data;
      try {
        await enqueueTurnEvent(turn, {
          type: "exec_event",
          requestId: event.requestId,
          sessionId: event.sessionId,
          turnId: event.turnId,
          direction: event.direction,
          remote: event.remote,
          data,
        }, data.length, done);
        await done.promise;
      } finally {
        turn.pendingWrites.delete(done);
      }
    });
  }

  function leaseRunner(turn, inner) {
    return {
      async run(args) {
        if (!turn.session || typeof sessionHost.acquireTurnLease !== "function") {
          throw protocolError("protocol-error", "turn resources require a host lease provider");
        }
        const lease = await sessionHost.acquireTurnLease({
          session: turn.session,
          requestId: turn.requestId,
          turnId: turn.turnId,
          accessor: args.resources,
          signal: args.ctx.signal,
          pendingExecIds: () => [...turn.pendingExec],
        });
        turn.resourceLease = lease;
        turn.leaseAcquired = true;
        let drainResult = null;
        try {
          turn.hostTurn?.setLease?.(lease);
          turn.runnerStarted = true;
          return await inner.run({ ...args, resources: lease.resources });
        } finally {
          try {
            if (turn.cancelRequested && !turn.modelSwitchCancelled) {
              await lease.cancel({ code: normalizedCancelReason(turn.cancelReason), message: "turn cancelled" });
            }
            drainResult = await lease.drain();
            turn.drainResult = drainResult;
            turn.hostTurn?.setDrainResult?.(drainResult);
          } finally {
            await lease.release();
            turn.resourceLease = null;
          }
        }
      },
    };
  }

  async function openTurnSession(frame, runRequest, io, signal) {
    const existing = openingTurnSessions.get(frame.session_id);
    if (existing) return existing;
    const known = openedTurnSessions.get(frame.session_id);
    const context = contextFromFrame(frame);
    if (
      known && !known.closed && sameSessionContext(known.context, context) &&
      typeof known.store?.getConversationState === "function"
    ) {
      const residentHistory = known.store.getConversationState().toBinary();
      if (Buffer.from(residentHistory).equals(Buffer.from(runRequest.conversationState.toBinary()))) {
        const previousParent = known.context.conversationIdentity?.parentToolCallId;
        const currentParent = context.conversationIdentity?.parentToolCallId;
        if (previousParent && currentParent && previousParent !== currentParent) {
          sessionHost.recordSubagentStarted?.(context, frame.session_id);
          known.context = {
            ...known.context,
            conversationIdentity: {
              ...known.context.conversationIdentity,
              parentToolCallId: currentParent,
            },
          };
        }
        log(`session.continue session=${frame.session_id}`);
        return known;
      }
    }
    if (known) {
      log(`session.replace session=${frame.session_id} reason=${sameSessionContext(known.context, context) ? "client-history" : "context"}`);
      await sessionHost.closeSession(known);
      openedTurnSessions.delete(frame.session_id);
    }
    const promise = (async () => {
      const adopted = takeAdoptedSession(frame.session_id);
      if (adopted) {
        const adoptedHistory = adopted.store?.getConversationState?.().toBinary?.();
        const withoutWorkspace = (value) => ({ ...value, workspaceOverride: null });
        const contextMatches = sameSessionContext(
          withoutWorkspace(adopted.context),
          withoutWorkspace(context),
        );
        const historyMatches = adoptedHistory &&
          Buffer.from(adoptedHistory).equals(Buffer.from(runRequest.conversationState.toBinary()));
        if (!adopted.closed && contextMatches && historyMatches) {
          adopted.context = context;
          openedTurnSessions.set(frame.session_id, adopted);
          return adopted;
        }
        try {
          await sessionHost.closeSession(adopted);
        } catch {}
      }
      const session = await withIo(io, () =>
        sessionHost.openSession({
          prepare: prepareFromRequest(runRequest, frame, io, signal),
          context,
        }));
      openedTurnSessions.set(frame.session_id, session);
      return session;
    })();
    return trackPending(openingTurnSessions, frame.session_id, promise);
  }

  async function withIo(io, fn) {
    return options.withIo ? options.withIo(io, fn) : fn();
  }

  function normalizeDrain(turn, result = turn.drainResult) {
    const rawIds = Array.isArray(result?.pendingExecIds)
      ? result.pendingExecIds
      : (Array.isArray(result?.pending_exec_ids) ? result.pending_exec_ids : []);
    const fallbackIds = turn?.pendingExec instanceof Set ? [...turn.pendingExec] : [];
    const ids = [...new Set(rawIds.length > 0 ? rawIds : fallbackIds)]
      .filter((id) => Number.isSafeInteger(id) && id >= 0)
      .sort((left, right) => Number(left) - Number(right))
      .slice(0, 256);
    if (!result) {
      if (!turn?.leaseAcquired) return { status: "not_applicable", pending_exec_ids: [] };
      return ids.length > 0
        ? { status: "timeout", pending_exec_ids: ids }
        : { status: "drained", pending_exec_ids: [] };
    }
    let status = result.status;
    if (!["drained", "timeout", "disconnected", "not_applicable"].includes(status)) {
      status = ids.length > 0 ? "timeout" : "drained";
    }
    if ((status === "drained" || status === "not_applicable") && ids.length > 0) {
      status = "timeout";
    }
    if (status === "not_applicable" && turn?.leaseAcquired) {
      status = "drained";
    }
    if ((status === "timeout" || status === "disconnected") && ids.length === 0) {
      // v2 requires pending Exec ids for non-drained wire results. Keep the
      // raw drainResult visible to switch/shutdown summary consumers, but emit
      // a protocol-valid terminal.
      status = "drained";
    }
    return { status, pending_exec_ids: ids };
  }

  function buildSettlement(turn, streamError, hostSettlement) {
    const cancelled =
      turn.cancelRequested === true || (turn.signal.aborted && !turn.forwardFailure);
    let outcome;
    let reason;
    let error;
    if (!streamError) {
      outcome = cancelled ? "cancelled" : "completed";
      reason = cancelled ? normalizedCancelReason(turn.cancelReason) : "completed";
      error = cancelled ? bridgeError("request-cancelled", "turn cancelled", "never") : null;
    } else {
      const info = connectFailure(streamError);
      const message = info.message;
      const failureCode = providerFailureCode(info.code, message);
      if (cancelled) {
        outcome = "cancelled";
        reason = normalizedCancelReason(turn.cancelReason);
        error = bridgeError("request-cancelled", "turn cancelled", "never");
      } else {
        outcome = "error";
        reason = errorReason(streamError);
        const failure = protocolError(failureCode, message, { retry: info.retry, fatal: true });
        error = bridgeError(failure.code, failure.message, failure.retry, info.details);
      }
    }
    if ((hostSettlement?.status === "error" || hostSettlement?.status === "cancelled") &&
      !(turn.forwardFailure && turn.cancelRequested !== true)) {
      const hostError = hostSettlement.error;
      const message = hostError instanceof Error
        ? hostError.message
        : (typeof hostError?.message === "string" ? hostError.message : String(hostError || "turn failed"));
      const hostFailure = connectFailure(hostError);
      const hostCancelled = hostSettlement.status === "cancelled" ||
        turn.cancelRequested === true || (turn.signal.aborted && !turn.forwardFailure) ||
        hostFailure.code === "canceled";
      const code = providerFailureCode(hostFailure.code, message);
      outcome = hostCancelled ? "cancelled" : "error";
      reason = hostCancelled ? normalizedCancelReason(turn.cancelReason) : errorReason(hostError);
      error = hostCancelled
        ? bridgeError("request-cancelled", "turn cancelled", "never")
        : bridgeError(code, hostFailure.message, hostFailure.retry, hostFailure.details);
    }
    if (turn.cancelReason === "client-disconnected") {
      outcome = "cancelled";
      reason = "client-disconnected";
      error = bridgeError("client-disconnected", turn.pendingExec.size
        ? "client disconnected; client-side tool completion was not confirmed"
        : "client disconnected", "never");
    }
    return {
      requestId: turn.requestId,
      turnId: turn.turnId,
      eventId: null,
      outcome,
      reason,
      drain: normalizeDrain(turn),
      usage: null,
      error,
    };
  }

  async function finalizeTurn(turn, streamError, { setupFailure = false } = {}) {
    if (turn.finalized) return;
    turn.finalized = true;
    let hostSettlement = null;
    let syntheticCancel = false;
    if (sessionMode && turn.hostTurn?.settled) {
      try {
        if (!turn.runnerStarted) {
          syntheticCancel = true;
          try {
            await hostedSessions.cancelTurn(
              { sessionId: turn.sessionId, requestId: turn.requestId, turnId: turn.turnId },
              { code: "lifecycle-ended", message: "host turn did not start" },
            );
          } catch {}
        }
        hostSettlement = await turn.hostTurn.settled;
      } catch (error) {
        streamError ??= error;
      }
    }
    const failure = turn.forwardFailure ?? streamError ?? null;
    const settlement = buildSettlement(
      turn,
      failure,
      syntheticCancel || (setupFailure && failure) ? null : hostSettlement,
    );
    let wrote = false;
    turn.settlement = settlement;
    try {
      startForwarding(turn, turn.hostTurn?.events ?? turn.outputEvents);
      await enqueueTurnEvent(turn, {
        type: "turn_end",
        requestId: settlement.requestId,
        turnId: settlement.turnId,
        eventId: settlement.eventId,
        settlement,
      }, 1);
      turn.outputEvents.finish();
      await turn.forwarded;
      wrote = Boolean(turn.terminalSent);
    } catch (error) {
      turn.io.fail?.(error);
    }
    try {
      await turn.hostTurn?.settle?.(settlement);
    } catch (error) {
      log(`host turn settlement failed: ${error.message}`);
    }
    turn.requestsClosed = true;
    turn.requests.close();
    await turn.execSubscription?.close?.();
    if (turn.inferenceRunId && options.onTurnIo) options.onTurnIo(turn.inferenceRunId, null);
    if (sessionMode && typeof hostedSessions.cancelTurn === "function") {
      try {
        await hostedSessions.cancelTurn(
          { sessionId: turn.sessionId, requestId: turn.requestId, turnId: turn.turnId },
          { code: "lifecycle-ended", message: "host turn settled" },
        );
      } catch {}
    }
    if (wrote) {
      rememberSettlement(turn.turnId, turn.requestId, turn.lifecycleId, turn.sessionId, settlement);
    } else {
      rememberFailedTerminal(turn);
    }
    releaseTurn(turn);
    turn.deferred.resolve(settlement);
  }

  async function executeLocalTurn(turn) {
    const startPump = () => {
      void (async () => {
        let failure = null;
        try {
          if (!turn.signal.aborted) await turn.adapter.executeTurn(turn);
        } catch (error) {
          failure = error;
        }
        await finalizeTurn(turn, failure);
      })();
      return Promise.resolve();
    };
    try {
      if (sessionMode) {
        const session = await openTurnSession(turn.frame, turn.runRequest, turn.io, turn.controller.signal);
        if (!session) throw protocolError("stale-request", "session is not open for the next turn");
        turn.session = session;
        if (completionItems) {
          turn.receipts = new CompletionReceipts(completionItems, turn.sessionId, turn.runRequest.conversationState);
          turn.receipts.prepare(turn.runRequest.action?.action);
        }
        const inner = runnerForSession(turn.sessionId, { requestId: turn.requestId, turnId: turn.turnId });
        if (!inner) throw protocolError("stale-request", "session has no hosted runner");
        const context = contextFromFrame(turn.frame);
        const turnInput = {
          session,
          context,
          requestId: turn.requestId,
          turnId: turn.turnId,
          rawRunRequest: turn.rawRunRequest,
          switchRevision: turn.switchRevision,
          signal: turn.signal,
          events: turn.outputEvents,
          onModelSwitchCancel: () => markModelSwitchCancel(turn),
        };
        if (options.host !== undefined) {
          turn.hostTurn = await options.host.runTurn(turnInput);
        } else {
          const sessionTurn = await hostedSessions.runTurn(turnInput);
          turn.hostTurn = {
            events: sessionTurn.events ?? turn.outputEvents,
            settled: sessionTurn.settled,
            setDrainResult(result) {
              turn.drainResult = result;
            },
            async settle(settlement) {
              if (typeof sessionTurn.settle === "function") await sessionTurn.settle(settlement);
            },
          };
        }
        if (!turn.hostTurn?.settled || typeof turn.hostTurn.settled.then !== "function") {
          throw protocolError("protocol-error", "sessions.runTurn must return a HostTurn with settled");
        }
        turn.execSubscription = installExecSubscription(turn);
        startForwarding(turn, turn.hostTurn.events ?? turn.outputEvents);
        turn.runner = leaseRunner(turn, inner);
        const inferenceRunId = randomUUID();
        const runContext = {
          run: {
            lifecycleId: turn.lifecycleId,
            inferenceRunId,
            sessionId: turn.sessionId,
            requestId: turn.requestId,
          },
          context,
          generateImageEnabled: turn.frame.generate_image_enabled,
          io: turn.io,
        };
        turn.inferenceRunId = inferenceRunId;
        if (options.onTurnIo) options.onTurnIo(inferenceRunId, turn.io);
        const bytes = turn.firstMessage.toBinary();
        await turn.requests.push(turn.firstMessage, bytes.length);
        if (options.runInTurnContext) options.runInTurnContext(runContext, startPump);
        else startPump();
      } else {
        turn.runner = options.hostedSessionRunner;
        turn.runnerStarted = true;
        startForwarding(turn, turn.outputEvents);
        const bytes = turn.firstMessage.toBinary();
        await turn.requests.push(turn.firstMessage, bytes.length);
        if (options.runInTurnContext) {
          options.runInTurnContext({ run: { lifecycleId: turn.lifecycleId, sessionId: turn.sessionId,
            requestId: turn.requestId } }, startPump);
        } else startPump();
      }
    } catch (error) {
      await finalizeTurn(turn, error, { setupFailure: true });
    }
  }

  async function rejectAdmission(frame, io, error) {
    const normalized = normalizeAdmissionError(error);
    try {
      await io.send("turn_admission", {
        response_to: frame.correlation_id,
        request_id: frame.request_id,
        session_id: frame.session_id,
        turn_id: frame.turn_id,
        status: "rejected",
        error: normalized,
      });
    } catch (sendError) {
      io.fail?.(sendError);
      throw sendError;
    }
    return { turnId: frame.turn_id, settled: Promise.resolve(null), admitted: false };
  }

  async function admitLocalTurn(input) {
    const { frame, io, message, runRequest, adapter } = input;
    if (turnsClosing || lifecycleClosing) {
      return rejectAdmission(frame, io, protocolError("shutdown-in-progress", "run service is closing"));
    }
    if (turnsById.has(frame.turn_id)) {
      return rejectAdmission(frame, io, protocolError("protocol-error", "turn id is already active"));
    }
    const previous = activeTurns.get(frame.session_id);
    if (previous) {
      if (frame.switch_revision == null && !previous.modelSwitchCancelled) {
        if (previous.local) {
          await requestLocalCancel(previous, "superseded", { ack: null });
        } else {
          try {
            await cancelTurn(
              {
                lifecycleId: previous.session.lifecycleId,
                sessionId: previous.session.sessionId,
                requestId: previous.requestId,
                turnId: previous.turnId,
              },
              { code: "superseded", message: "turn superseded by a continuation" },
            );
          } catch (error) {
            if (error.code === "stale-request") {
              // already settled; wait for its identity-scoped settlement below
            } else {
              return rejectAdmission(frame, io, error);
            }
          }
        }
      }
      await previous.settled;
    }
    if (turnsClosing || lifecycleClosing) {
      return rejectAdmission(frame, io, protocolError("shutdown-in-progress", "run service is closing"));
    }
    if (activeTurns.has(frame.session_id)) {
      return rejectAdmission(frame, io, protocolError("protocol-error", "session already has an active turn"));
    }
    const controller = new AbortController();
    const turn = {
      local: true,
      frame,
      requestId: frame.request_id,
      sessionId: frame.session_id,
      turnId: frame.turn_id,
      lifecycleId: frame.lifecycle_id,
      switchRevision: frame.switch_revision ?? null,
      rawRunRequest: message.toBinary(),
      runRequest,
      firstMessage: message,
      io,
      adapter,
      controller,
      signal: controller.signal,
      requests: new BoundedQueue({ maxItems: maxQueueItems, maxBytes: maxQueueBytes, timeoutMs: queueTimeoutMs }),
      outputEvents: makeOutputQueue(),
      forwarded: Promise.resolve(),
      forwardingStarted: false,
      deferred: Promise.withResolvers(),
      context: input.context ?? (options.createContext ? options.createContext() : null),
      officialTurnId: null,
      inferenceRunId: null,
      hostTurn: null,
      session: null,
      resourceLease: null,
      leaseAcquired: false,
      drainResult: null,
      pendingExec: new Set(),
      pendingWrites: new Set(),
      terminalSent: false,
      thinkingPhaseHasText: false,
      cancelRequested: false,
      cancelReason: null,
      clientCancelAction: false,
      modelSwitchCancelled: false,
      receipts: null,
      execSubscription: null,
      runnerStarted: false,
      runner: null,
      finalized: false,
      forwardFailure: null,
      onModelSwitchCancel: () => markModelSwitchCancel(turn),
    };
    turn.settled = turn.deferred.promise;
    turn.events = turn.outputEvents;
    activeTurns.set(turn.sessionId, turn);
    turnsById.set(turn.turnId, turn);
    try {
      await io.send("turn_admission", {
        response_to: frame.correlation_id,
        request_id: frame.request_id,
        session_id: frame.session_id,
        turn_id: frame.turn_id,
        status: "accepted",
        error: null,
      });
    } catch (error) {
      releaseTurn(turn);
      io.fail?.(error);
      throw error;
    }
    await executeLocalTurn(turn);
    return { turnId: turn.turnId, settled: turn.settled, admitted: true };
  }

  async function requestLocalCancel(turn, reasonCode, { ack = null, frame = null, io = null } = {}) {
    const code = normalizedCancelReason(reasonCode);
    await cancelTurnCascade(turn, code);
    const sendAck = async () => {
      if (!ack || !io) return;
      if (turn.finalized) {
        await turn.settled;
        if (!turn.terminalSent) {
          throw protocolError("local-loop-unavailable", "turn terminal was not written");
        }
        await sendTurnCancelAck(io, frame, "already_settled");
        return;
      }
      await sendTurnCancelAck(io, frame, "accepted");
    };
    if (code === "shutdown" || code === "client-disconnected") {
      observeClientCancel(turn, code);
      let failure = null;
      if (
        turn.adapter?.deliverCancelAction &&
        !turn.cancelActionDelivered &&
        !turn.clientCancelAction &&
        !turn.requestsClosed
      ) {
        turn.cancelActionDelivered = true;
        try {
          await turn.adapter.deliverCancelAction(turn, code);
        } catch (error) {
          failure = error;
          if (!turn.signal.aborted) turn.controller.abort();
        }
      }
      if (code === "client-disconnected") {
        try {
          await turn.resourceLease?.cancel({ code, message: frame?.reason?.message || "client disconnected" });
        } catch (error) {
          failure ??= error;
        }
        turn.requestsClosed = true;
        turn.requests.finish();
      }
      if (failure) throw failure;
      await sendAck();
      return;
    }
    observeClientCancel(turn, code);
    if (turn.clientCancelAction || turn.cancelActionDelivered) {
      await sendAck();
      return;
    }
    if (!turn.signal.aborted) turn.controller.abort();
    await sendAck();
  }

  async function cancelRun(frame, io) {
    if (frame.reason?.code === "model-switch") {
      throw protocolError("protocol-error", "model switch must use finish_model_switch");
    }
    const active = turnsById.get(frame.turn_id);
    if (active) {
      if (active.requestId !== frame.request_id) {
        throw protocolError("stale-request", "cancel identity does not match the active turn");
      }
      if (active.local) {
        if (active.finalized) {
          await active.settled;
          if (!active.terminalSent) {
            throw protocolError("local-loop-unavailable", "turn terminal was not written");
          }
          await sendTurnCancelAck(io, frame, "already_settled");
          return;
        }
        await requestLocalCancel(active, frame.reason?.code || "user", { ack: true, frame, io });
        return;
      }
      await sendTurnCancelAck(io, frame, "accepted");
      try {
        return await cancelTurn(
          { lifecycleId: active.session.lifecycleId, sessionId: active.session.sessionId,
            requestId: active.requestId, turnId: active.turnId },
          frame.reason || { code: "user", message: "turn cancelled" },
        );
      } catch (error) {
        log(`hosted turn cancellation failed after acknowledgement: ${error.message}`);
        return undefined;
      }
    }
    const settled = settledTurns.get(frame.turn_id);
    if (settled) {
      if (settled.requestId !== frame.request_id) {
        throw protocolError("stale-request", "cancel identity does not match the settled turn");
      }
      await sendTurnCancelAck(io, frame, "already_settled");
      return;
    }
    const failed = failedTurns.get(frame.turn_id);
    if (failed) {
      if (failed.requestId !== frame.request_id) {
        throw protocolError("stale-request", "cancel identity does not match the failed turn");
      }
      throw protocolError("local-loop-unavailable", "turn terminal was not written");
    }
    await sendTurnCancelAck(io, frame, "stale");
  }

  function observeClientCancel(turn, reason) {
    if (!turn.cancelRequested) {
      turn.cancelRequested = true;
      turn.cancelReason = reason || "user";
    } else if (reason === "client-disconnected") {
      turn.cancelReason = reason;
    }
  }

  async function cancelTurnCascade(turn, reason) {
    if (!turn || turn.backgroundCancelled || reason === "superseded") return;
    turn.backgroundCancelled = true;
    try {
      if (reason === "client-disconnected") {
        await sessionHost.cancelTurnShells?.(turn.sessionId, turn.turnId);
      } else if (turn.frame?.conversation_identity?.parent_conversation_id) {
        await sessionHost.cancelBackgroundWork?.(turn.sessionId);
      }
    } catch (error) {
      log(`background work cancellation failed for ${turn.sessionId}: ${error.message}`);
    }
  }

  function beginClose() {
    turnsClosing = true;
  }

  async function closeTurns(
    reason = { code: "shutdown", message: "run service closing" },
    options = {},
  ) {
    turnsClosing = true;
    turnsClosed = true;
    const waitTimeoutMs = Math.min(closeTimeoutMs, options.timeoutMs ?? closeTimeoutMs);
    const active = activeTurnRecords();
    if (active.length > 256) {
      throw protocolError("protocol-error", "shutdown active turns exceed the protocol bound");
    }
    const snapshot = active.map((turn) => ({
      requestId: turn.requestId,
      turnId: turn.turnId,
      turn,
    }));
    const hostedCancels = [];
    for (const { turn } of snapshot) {
      if (!turn.local) {
        const identity = {
          lifecycleId: turn.session.lifecycleId,
          sessionId: turn.session.sessionId,
          requestId: turn.requestId,
          turnId: turn.turnId,
        };
        hostedCancels.push(
          boundedClose(
            cancelTurn(identity, reason),
            waitTimeoutMs,
            "hosted turn did not cancel during shutdown close",
          ).catch(() => {}),
        );
        continue;
      }
      const cancellationInFlight = turn.clientCancelAction || turn.cancelActionDelivered;
      if (!turn.cancelRequested) {
        turn.cancelRequested = true;
        turn.cancelReason = normalizedCancelReason(reason.code || "shutdown");
      }
      if (!cancellationInFlight && !turn.signal.aborted) turn.controller.abort();
      turn.requestsClosed = true;
      if (cancellationInFlight) turn.requests.finish();
      else turn.requests.close();
    }
    if (snapshot.length === 0) return { turns: [], error: null };
    const deadline = new Promise((resolve) => {
      const timer = setTimeout(resolve, waitTimeoutMs);
      timer.unref?.();
    });
    await Promise.race([
      Promise.all([
        ...snapshot.map(({ turn }) => turn.settled.catch(() => {})),
        ...hostedCancels,
      ]),
      deadline,
    ]);
    return { turns: snapshot.map(({ turn }) => turnSummary(turn)), error: null };
  }

  function turnSummary(turn) {
    const nonDrained = () =>
      turn.local &&
      (turn.drainResult?.status === "timeout" || turn.drainResult?.status === "disconnected")
        ? turn.drainResult.status
        : null;
    const drainStatus = () => {
      if (!turn.local) return "not_applicable";
      const rawNonDrained = nonDrained();
      if (rawNonDrained) return rawNonDrained;
      if (turnIsSettled(turn)) return turn.settlement?.drain?.status ?? "not_applicable";
      if (turn.drainResult) return normalizeDrain(turn).status;
      if (turn.leaseAcquired) return "timeout";
      return "not_applicable";
    };
    return {
      get request_id() { return turn.requestId; },
      get turn_id() { return turn.turnId; },
      get settlement() { return turnIsSettled(turn) ? "settled" : "unsettled"; },
      get drain_status() { return drainStatus(); },
    };
  }

  function activeTurnSummary() {
    const active = activeTurnRecords();
    if (active.length > 256) {
      throw protocolError("protocol-error", "shutdown active turns exceed the protocol bound");
    }
    return active.map(turnSummary);
  }

  const builtHost = {
    openSession,
    runTurn: (input) => hostedSessions.runTurn(input),
    cancelTurn: (identity, reason) => hostedSessions.cancelTurn(identity, reason),
    closeSession: (session, reason) => closeSession(session, reason),
    subscribeExecEvents,
    publishExecEvent: async (event) => {
      const transformed = await hostedSessions.observeExecEvent?.(event);
      return publishExecEvent(transformed ?? event);
    },
    acquireTurnLease,
    interruptSessionTree: (target, reason) => hostedSessions.interruptSessionTree?.(target, reason),
    cancelBackgroundWork: (sessionId) => hostedSessions.cancelBackgroundWork?.(sessionId),
    cancelTurnShells: (sessionId, turnId) => hostedSessions.cancelTurnShells?.(sessionId, turnId),
    observeConversationAction: (sessionId, runId, action) =>
      hostedSessions.observeConversationAction?.(sessionId, runId, action),
    observeExecEvent: (event) => hostedSessions.observeExecEvent?.(event),
    recordSubagentStarted: (context, childSessionId) =>
      hostedSessions.recordSubagentStarted?.(context, childSessionId),
  };
  const sessionHost = options.host ?? builtHost;

  function runnerForSession(sessionId, identity) {
    if (options.runnerFor) return options.runnerFor(sessionId, identity);
    return hostedRunnerFor ? hostedRunnerFor(sessionId, identity) : null;
  }

  return Object.freeze({
    sessions: hostedSessions,
    get: (sessionId) => openSessions.get(sessionId) ?? hostedSessions.get?.(sessionId) ?? null,
    runnerFor: runnerForSession,
    openSession,
    runTurn,
    cancelTurn,
    closeSession,
    closeAdoptedSession,
    adoptSession,
    finishModelSwitchSource,
    lastEventId,
    closeLifecycle,
    activeTurn,
    activeTurnCount,
    subscribeExecEvents,
    publishExecEvent: (event) => sessionHost.publishExecEvent(event),
    acquireTurnLease: (input) => sessionHost.acquireTurnLease(input),
    recordSubagentStarted: (context, childSessionId) =>
      sessionHost.recordSubagentStarted?.(context, childSessionId),
    assertLifecycleOpen,
    admitLocalTurn,
    rejectAdmission,
    cancelRun,
    beginClose,
    closeTurns,
    activeTurnSummary,
    isClosing: () => turnsClosing || lifecycleClosing,
    observeClientCancel,
    cancelTurnCascade,
    emitServerMessage,
    emitExecEvent,
    getActiveTurnForMessage(frame) {
      const turn = turnsById.get(frame.turn_id);
      if (
        !turn ||
        turn.finalized ||
        turn.requestId !== frame.request_id ||
        turn.sessionId !== frame.session_id
      ) {
        throw protocolError("stale-request", "client_message does not belong to an active turn");
      }
      return turn;
    },
    isSettledTurn: (turnId) => settledTurns.has(turnId),
    interruptSessionTree: (target, reason) => sessionHost.interruptSessionTree?.(target, reason),
    cancelBackgroundWork: (sessionId) => sessionHost.cancelBackgroundWork?.(sessionId),
    cancelTurnShells: (sessionId, turnId) => sessionHost.cancelTurnShells?.(sessionId, turnId),
    observeConversationAction: (sessionId, runId, action) =>
      sessionHost.observeConversationAction?.(sessionId, runId, action),
  });
}

module.exports = Object.freeze({ createTurnOwner, contextFromFrame });
