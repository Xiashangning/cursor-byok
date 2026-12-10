// Real local-loop entrypoint: inherited lock identity, hello handshake, and
// the executable BYOK application (hosted session + storage + inference +
// agent tools) assembled from the extracted 3.27 runtime.
"use strict";

const fs = require("node:fs");
const path = require("node:path");
const { AsyncLocalStorage } = require("node:async_hooks");
const { createHash, randomUUID } = require("node:crypto");

const runtime = require("../index.cjs");
const {
  CLIENT_VERSION,
  createBridge,
  createBridgeApplication,
  assertInheritedLock,
  isLifecycleId,
} = require("./main.cjs");
const { createRunService } = require("./run.cjs");
const { createTransportApplication } = require("./transport.cjs");
const { createSessionService } = require("./sessions.cjs");
const { createHostStorage, createDurableStorageBackend } = require("./storage.cjs");
const { createClientBlobStore } = require("./client_blobs.cjs");
const { createSwitchService } = require("./switch.cjs");
const { createInferenceBridge } = require("./inference.cjs");
const { createAgentToolsClient } = require("./agent_tools.cjs");
const {
  PROTOCOL_VERSION,
  MAX_FRAME_BYTES,
  protocolError,
  bridgeError,
  connectFailure,
  invocationFailure,
  decodeFrame,
  encodeFrame,
} = require("./protocol.cjs");

function log(line) {
  process.stderr.write(`[local-loop] ${line}\n`);
}

function readEnvironment(env) {
  const rawFd = env.BYOK_LOCAL_LOOP_LOCK_FD;
  const lockPath = env.BYOK_LOCAL_LOOP_LOCK_PATH;
  if (!rawFd || !/^\d+$/.test(rawFd)) {
    throw protocolError("local-loop-unavailable", "missing inherited local-loop lock descriptor", {
      fatal: true,
    });
  }
  if (typeof lockPath !== "string" || lockPath.length === 0) {
    throw protocolError("local-loop-unavailable", "missing inherited local-loop lock path", {
      fatal: true,
    });
  }
  return { fd: Number(rawFd), path: lockPath };
}

function verifyLock(lock) {
  let pathStats;
  try {
    pathStats = fs.statSync(lock.path);
  } catch (error) {
    throw protocolError(
      "local-loop-unavailable",
      `inherited lock path is invalid: ${error.message}`,
      { fatal: true },
    );
  }
  if (!pathStats.isFile()) {
    throw protocolError("local-loop-unavailable", "inherited lock path is not a regular file", {
      fatal: true,
    });
  }
  const expected = { dev: String(pathStats.dev), ino: String(pathStats.ino) };
  assertInheritedLock(lock.fd, expected);
  return expected;
}

function readManifest(assetsDir) {
  const manifestPath = path.join(assetsDir, "generated/manifest.json");
  const bytes = fs.readFileSync(manifestPath);
  const manifest = JSON.parse(bytes.toString("utf8"));
  if (manifest.clientVersion !== CLIENT_VERSION) {
    throw protocolError(
      "local-loop-unavailable",
      `manifest client version ${manifest.clientVersion} does not match ${CLIENT_VERSION}`,
      { fatal: true },
    );
  }
  const runtimeRecord = (manifest.files || []).find((file) => file.path === "runtime.cjs");
  if (!runtimeRecord) {
    throw protocolError("local-loop-unavailable", "manifest does not list runtime.cjs", {
      fatal: true,
    });
  }
  return {
    target: manifest.target,
    manifestSha256: createHash("sha256").update(bytes).digest("hex"),
    runtimeSha256: runtimeRecord.sha256,
  };
}

async function readFirstFrame(input) {
  let buffer = Buffer.alloc(0);
  const iterator = input[Symbol.asyncIterator]();
  for (;;) {
    const next = await iterator.next();
    if (next.done) {
      throw protocolError("ipc-eof", "stdin closed before hello", { fatal: true });
    }
    const chunk = Buffer.isBuffer(next.value) ? next.value : Buffer.from(next.value);
    buffer = Buffer.concat([buffer, chunk]);
    if (buffer.length >= 4) {
      const length = buffer.readUInt32BE(0);
      if (length < 1 || length > MAX_FRAME_BYTES) {
        throw protocolError("frame-too-large", `hello frame length ${length} is invalid`, {
          fatal: true,
        });
      }
      if (buffer.length >= 4 + length) {
        const frameBytes = buffer.subarray(0, 4 + length);
        const leftover = buffer.subarray(4 + length);
        const frame = decodeFrame(frameBytes.subarray(4), { direction: "R2N" });
        return {
          frame,
          frameBytes,
          rest: (async function* () {
            try {
              yield Buffer.from(frameBytes);
              if (leftover.length > 0) yield Buffer.from(leftover);
              for (;;) {
                const value = await iterator.next();
                if (value.done) return;
                yield value.value;
              }
            } finally {
              await iterator.return?.();
            }
          })(),
        };
      }
    }
  }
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

function createSessionHost({ lifecycleId, adapter, onResourceChange, storageDir, desktopBridge, backgroundShells }) {
  const sessions = new Map();
  const official = createSessionService({
    lifecycleId,
    adapter,
    runtime,
    log,
    desktopBridge,
    backgroundShells,
  });
  const metadataStorage = storageDir === undefined ? null : new runtime.AgentHostStorage(storageDir);
  const metadataStore = metadataStorage?.openGlobalStore();
  const sessionRecords = metadataStore
    ? new runtime.DaemonSessionRecords(
        metadataStore,
        { hasNativeSession: (sessionId) => sessions.has(sessionId) },
        { warn: log },
      )
    : null;
  let closing = false;

  function settleSessionTurn(record, settlement) {
    const turn = record.turn;
    if (!turn || turn.done) return;
    turn.done = true;
    turn.settlement = settlement;
    turn.input.signal?.removeEventListener("abort", turn.onAbort);
    turn.settled.resolve(settlement);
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

  function outcomeError(outcome) {
    if (outcome.status === "cancelled") {
      return bridgeError("request-cancelled", "turn cancelled", "never");
    }
    if (outcome.status !== "error") return null;
    const failure = connectFailure(outcome.error);
    const code = failure.code === "protocol-error" && failure.message.includes("provider error:")
      ? "unavailable" : failure.code;
    return bridgeError(code, failure.message, failure.retry, failure.details);
  }

  function cancellation(record, reason) {
    return settlementOfTurn(
      record.turn,
      "cancelled",
      bridgeError("request-cancelled", reason?.message || "turn cancelled", "never"),
    );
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

  function runnerFor(record, identity) {
    return {
      async run(args) {
        if (closing || record.closed) throw protocolError("shutdown-in-progress", "lifecycle is closing");
        const pending = record.turn;
        if (!pending || pending.requestId !== identity.requestId || pending.turnId !== identity.turnId) {
          throw protocolError("stale-request", "hosted runner does not belong to the pending turn");
        }
        if (pending.done) return;
        if (record.active) {
          throw protocolError("protocol-error", "session already has an active turn");
        }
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
        record.active = active;
        record.listener = args.listener;
        if (record.listener && typeof record.listener.query === "function") {
          const originalQuery = record.listener.query.bind(record.listener);
          record.listener.query = (ctx, query) =>
            raceInteractionQuery(originalQuery(ctx, query), ctx.signal);
        }
        record.checkpointHandler = args.checkpointHandler;
        record.resources.bind(args.resources, {
          requestId: identity.requestId,
          turnId: identity.turnId,
        });
        let releaseBlobs = () => {};
        const sessionStore = record.blobs?.store ?? record.store;
        const blobStore = sessionStore.getBlobStore();
        let settlement;
        let failure = null;
        try {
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
          record.resources.release({
            requestId: identity.requestId,
            turnId: identity.turnId,
          });
          releaseBlobs();
          record.listener = null;
          record.checkpointHandler = null;
          record.active = null;
          pending.cancel = null;
          settleSessionTurn(record, settlement);
        }
        if (failure) throw failure;
      },
    };
  }

  function registerSession({ context, store, resources, hosted, blobs }) {
    const events = hosted.events;
    const record = {
      lifecycleId,
      sessionId: context.sessionId,
      context,
      store,
      blobs,
      hosted,
      events,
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
      if (record.checkpointHandler) {
        await record.checkpointHandler.handleCheckpoint(ctx, checkpoint);
      }
    };
    const sendUpdate = hosted.interactionListener.sendUpdate.bind(hosted.interactionListener);
    hosted.interactionListener.sendUpdate = async (ctx, update) => {
      official.observeInjectionState(record.sessionId, update);
      await sendUpdate(ctx, update);
      if (record.listener) await record.listener.sendUpdate(ctx, update);
    };
    // Tools ask the client through the serveRun interaction listener; the
    // hosted event log remains the durable mirror for updates. A query
    // outside an active turn is stale instead of waiting forever.
    hosted.interactionListener.query = (ctx, query) => {
      if (!record.listener) {
        throw protocolError("stale-request", "interaction query has no active turn");
      }
      return raceInteractionQuery(
        record.listener.query(ctx, query),
        record.active?.signal,
      );
    };
    sessions.set(record.sessionId, record);
    return record;
  }

  const sessionsApi = {
    async createHostedSession({ context, store }) {
      if (closing) throw protocolError("shutdown-in-progress", "lifecycle is closing");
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
        onResourceChange?.({ sessionId: context.sessionId, ...event }),
      );
      const durableStore = store;
      // Best-of-N worktree ownership is settled by the transport terminal
      // while its child row is active; keep its durable store as the primary
      // runtime store and use the client KV path for ordinary hosted turns.
      const useClientBlobStore = context.conversationIdentity?.subagentKind !== "best-of-n-runner";
      const blobs = useClientBlobStore ? createClientBlobStore(durableStore) : null;
      const hosted = await official.openSession({
        context,
        store: blobs?.store ?? durableStore,
        options: {
          adapter,
          createResources: () => resources.proxy,
          disposeResources: async () => {},
        },
      });
      return registerSession({ context, store: durableStore, resources, hosted, blobs });
    },
    interruptSessionTree(target, reason) {
      return official.interruptSessionTree(target, reason);
    },
    cancelBackgroundWork(sessionId) {
      return official.cancelBackgroundWork(sessionId);
    },
    sendMessageToAgent(input) {
      return official.sendMessageToAgent(input);
    },
    observeConversationAction(sessionId, runId, action) {
      official.observeConversationAction(sessionId, runId, action);
    },
    observeExecEvent(event) {
      return official.observeExecEvent(event);
    },
    recordSubagentStarted(context, childSessionId) {
      return official.recordSubagentStarted(context, childSessionId);
    },

    async runTurn(input) {
      const record = sessions.get(input?.session?.sessionId);
      if (!record || record !== input.session || record.closed) {
        throw protocolError("stale-request", "runTurn target session is not open");
      }
      if (closing) throw protocolError("shutdown-in-progress", "lifecycle is closing");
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
      return {
        events: input.events,
        settled: settled.promise,
      };
    },

    async cancelTurn(identity, reason) {
      const record = sessions.get(identity.sessionId);
      const pending = record?.turn;
      if (
        !record ||
        !pending ||
        pending.requestId !== identity.requestId ||
        pending.turnId !== identity.turnId
      ) {
        throw protocolError("stale-request", "cancel target is not the active turn");
      }
      if (pending.done) return pending.settlement;
      if (record.active?.officialTurnId) {
        await official.interrupt(record.sessionId, record.active.officialTurnId, reason);
      } else {
        settleSessionTurn(record, cancellation(record, reason));
      }
      return pending.settled.promise;
    },

    async closeSession(record) {
      if (!record || record.closed) return;
      record.closed = true;
      const pending = record.turn;
      if (pending && !pending.done) {
        const reason = { code: "shutdown", message: "session closing" };
        if (record.active?.officialTurnId) {
          await official.interrupt(record.sessionId, record.active.officialTurnId, reason);
        } else {
          settleSessionTurn(record, cancellation(record, reason));
        }
        await pending.settled.promise;
      }
      await official.unload(record.sessionId);
      sessions.delete(record.sessionId);
    },

    get(sessionId) {
      return sessions.get(sessionId) ?? null;
    },

    lastEventId(sessionId) {
      const record = sessions.get(sessionId);
      if (!record || record.closed) return null;
      return record.events.getLastEventId().toString();
    },

    /**
     * The only model-switch cancellation entry. It submits the runtime's real
     * CancelAction through the active ControlledConversationActionManager, keeps
     * the old turn stream open, and waits for its real settlement.
     */
    async cancelForModelSwitch(sessionId, turnId, switchId) {
      const record = sessions.get(sessionId);
      const active = record?.active;
      if (!record || !active || active.turnId !== turnId) {
        throw protocolError("stale-request", "model-switch target is not the active turn");
      }
      if (!active.officialTurnId) {
        throw protocolError(
          "stale-request",
          "model-switch target has no registered official turn",
        );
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
      closing = true;
      try {
        const pending = [...sessions.values()]
          .map((record) => record.turn)
          .filter((turn) => turn && !turn.done);
        for (const record of sessions.values()) {
          if (!record.turn || record.turn.done) continue;
          const reason = { code: "shutdown", message: "lifecycle closing" };
          if (record.active?.officialTurnId) {
            await official.interrupt(record.sessionId, record.active.officialTurnId, reason);
          } else {
            settleSessionTurn(record, cancellation(record, reason));
          }
        }
        await Promise.all(pending.map((turn) => turn.settled.promise));
        for (const record of sessions.values()) record.closed = true;
        sessions.clear();
        await official.closeLifecycle();
      } finally {
        metadataStore?.close();
      }
    },
  };

  return {
    sessions: sessionsApi,
    completionItems: metadataStore?.items,
    runnerFor: (sessionId, identity) => {
      const record = sessions.get(sessionId);
      return record && runnerFor(record, identity);
    },
  };
}

function createRuntimeInferenceClient({ inference, turnContext, onRunIo }) {
  const activeRuns = new Map();

  function context() {
    const value = turnContext.getStore();
    if (!value) {
      throw protocolError("protocol-error", "inference ran outside a hosted turn");
    }
    return value;
  }

  async function* runInference(requests, options) {
    const state = context();
    const queue = [];
    let wake = Promise.withResolvers();
    let done = false;
    let failure = null;
    const push = (message) => {
      queue.push(message);
      wake.resolve();
      wake = Promise.withResolvers();
    };
    const runId = activeRuns.has(state.run.inferenceRunId) ? randomUUID() : state.run.inferenceRunId;
    const run = { ...state.run, inferenceRunId: runId };
    if (runId !== state.run.inferenceRunId) onRunIo?.(runId, state.io);
    activeRuns.set(runId, push);
    const invokeTasks = new Set();
    const controller = new AbortController();
    const signal = controller.signal;
    const requestsAborted = Symbol("requests-aborted");
    const requestAbort = Promise.withResolvers();
    let requestsClosing = false;
    const closeRequests = () => {
      requestsClosing = true;
      requestAbort.resolve(requestsAborted);
    };
    const onAbort = () => {
      controller.abort();
      closeRequests();
    };
    if (options.signal?.aborted) controller.abort();
    else options.signal?.addEventListener("abort", onAbort, { once: true });

    function invocationMessage(invocationId, response) {
      return new runtime.RunInferenceServerMessage({
        message: {
          case: "invocationResponse",
          value: new runtime.RunInferenceInvocationResponse({ invocationId, response }),
        },
      });
    }

    function invocationEnd(invocationId, error) {
      return new runtime.RunInferenceServerMessage({
        message: {
          case: "invocationEnd",
          value: new runtime.RunInferenceInvocationEnd({
            invocationId,
            ...(error === undefined ? {} : { error }),
          }),
        },
      });
    }

    async function invoke(model) {
      const wireInvocationId = model.invocationId;
      let cancelPromise = null;
      let cancelFailure = null;
      const requestCancel = () => {
        if (!cancelPromise) {
          cancelPromise = inference.cancelInvocation({ run, wireInvocationId }).catch((error) => {
            if (error.code !== "invocation-not-found") cancelFailure = error;
          });
        }
        return cancelPromise;
      };
      if (signal.aborted) requestCancel();
      else signal.addEventListener("abort", requestCancel, { once: true });
      try {
        const stream = inference.invoke({
          run,
          wireInvocationId,
          request: Buffer.from(model.toBinary()),
          signal,
        });
        for await (const bytes of stream) {
          const response = runtime.InferenceStreamResponse.fromBinary(bytes);
          push(invocationMessage(wireInvocationId, response));
        }
        push(invocationEnd(wireInvocationId));
      } catch (error) {
        if (signal.aborted || error?.code === "request-cancelled") {
          push(invocationEnd(wireInvocationId, { code: 1, message: "invocation cancelled" }));
        } else {
          push(invocationEnd(wireInvocationId, invocationFailure(error)));
        }
      } finally {
        signal.removeEventListener("abort", requestCancel);
        if (signal.aborted) {
          await requestCancel();
          if (cancelFailure) throw cancelFailure;
        }
      }
    }

    const requestIterator = requests[Symbol.asyncIterator]();
    let requestsEnded = false;
    const pump = (async () => {
      try {
        for (;;) {
          if (requestsClosing) break;
          const next = await Promise.race([requestIterator.next(), requestAbort.promise]);
          if (next === requestsAborted) break;
          if (next.done) {
            requestsEnded = true;
            break;
          }
          const message = next.value;
          const payload = message.message;
          if (!payload) continue;
          switch (payload.case) {
            case "runRequest": {
              run.sessionId = payload.value.conversationId || run.sessionId;
              const bytes = await inference.runReady({
                run,
                context: state.context,
                request: Buffer.from(payload.value.toBinary()),
                signal,
              });
              const ready = runtime.RunInferenceRunReady.fromBinary(bytes);
              const description = inference.subagentCatalogDescription?.(runId);
              if (typeof description === "string" && description.length > 0) {
                const config = ready.promptModelMetadata?.subagentModelConfig;
                if (config) config.description = description;
              }
              push(
                new runtime.RunInferenceServerMessage({
                  message: { case: "runReady", value: ready },
                }),
              );
              break;
            }
            case "invokeModel": {
              const task = invoke(payload.value);
              invokeTasks.add(task);
              task
                .finally(() => invokeTasks.delete(task))
                .catch((error) => log(`invocation ${payload.value.invocationId} failed: ${error.message}`));
              break;
            }
            case "cancelInvocation": {
              await inference.cancelInvocation({
                run,
                wireInvocationId: payload.value.invocationId,
              });
              break;
            }
            case "finishRun": {
              await inference.finishRun(run, payload.value);
              break;
            }
            case "clientHeartbeat":
              break;
            case "agentEvent":
            case "runRequestLog":
            case "subagentModelsResolved":
            case "clientFirstCallTimings":
              break;
            default:
              throw protocolError("protocol-error", `unsupported RunInference client message ${payload.case}`);
          }
        }
      } catch (error) {
        failure = error;
      } finally {
        if (!requestsEnded) {
          void Promise.resolve().then(() => requestIterator.return?.()).catch(() => {});
        }
        done = true;
        wake.resolve();
        wake = Promise.withResolvers();
      }
    })();

    try {
      for (;;) {
        while (queue.length > 0) yield queue.shift();
        if (failure) throw failure;
        if (done) {
          if (invokeTasks.size > 0) {
            await Promise.race([Promise.allSettled([...invokeTasks]), wake.promise]);
            continue;
          }
          while (queue.length > 0) yield queue.shift();
          return;
        }
        await wake.promise;
      }
    } finally {
      options.signal?.removeEventListener("abort", onAbort);
      closeRequests();
      controller.abort();
      await pump.catch(() => {});
      await Promise.allSettled([...invokeTasks]);
      if (activeRuns.get(runId) === push) activeRuns.delete(runId);
      if (runId !== state.run.inferenceRunId) onRunIo?.(runId, null);
    }
  }

  return {
    async handleHeartbeat(frame) {
      const push = activeRuns.get(frame.inference_run_id);
      if (!push) return;
      push(
        new runtime.RunInferenceServerMessage({
          message: { case: "heartbeat", value: new runtime.RunInferenceHeartbeat() },
        }),
      );
    },
    runInference,
    recordAgentFollowupClassification() {},
    recordAgentPostTurnLabeling() {},
  };
}

function createFrameTransport(getIo) {
  function io(fields) {
    const current = getIo(fields);
    if (!current) {
      throw protocolError("protocol-error", "frame transport used before the bridge accepted a turn");
    }
    return current;
  }
  return {
    request: (type, fields, options) => io(fields).request(type, fields, options),
    stream: (type, fields, signal, options) => io(fields).openStream(type, fields, { ...(options || {}), signal }),
  };
}

function createRunHost({ host, hostApp, switches }) {
  return Object.freeze({
    openSession(input) {
      const adopted = switches.takeAdopted(input?.context?.sessionId);
      if (adopted) {
        if (adopted.sessionId !== input.context.sessionId) {
          throw protocolError("protocol-error", "adopted session id does not match the context");
        }
        return Promise.resolve(adopted);
      }
      return hostApp.openSession(input);
    },
    runTurn: (input) => hostApp.runTurn(input),
    interruptSessionTree: (target, reason) => host.sessions.interruptSessionTree(target, reason),
    cancelBackgroundWork: (sessionId) => host.sessions.cancelBackgroundWork(sessionId),
    cancelTurnShells: (sessionId, turnId) => host.sessions.cancelTurnShells(sessionId, turnId),
    observeConversationAction: (sessionId, runId, action) => host.sessions.observeConversationAction(sessionId, runId, action),
    closeSession: (session) => hostApp.closeSession(session),
    subscribeExecEvents: (listener) => hostApp.subscribeExecEvents(listener),
    async publishExecEvent(event) {
      const transformed = await host.sessions.observeExecEvent(event);
      return hostApp.publishExecEvent(transformed ?? event);
    },
    acquireTurnLease: (input) => hostApp.acquireTurnLease(input),
    recordSubagentStarted: (context, childSessionId) =>
      hostApp.recordSubagentStarted(context, childSessionId),
  });
}

async function main(env = process.env) {
  const lock = readEnvironment(env);
  const expected = verifyLock(lock);
  const assetsDir = path.resolve(__dirname, "..");
  const manifest = readManifest(assetsDir);
  const first = await readFirstFrame(process.stdin);
  if (!first.frame || first.frame.type !== "hello") {
    throw protocolError("protocol-error", "the first frame must be hello", { fatal: true });
  }
  if (!isLifecycleId(first.frame.lifecycle_id)) {
    throw protocolError("protocol-error", "hello lifecycle id must be a canonical UUID v4", {
      fatal: true,
    });
  }
  const expectedShell = String(first.frame.node_version).split(".")[0];
  const actualShell = String(process.versions.node).split(".")[0];
  if (expectedShell !== actualShell) {
    throw protocolError(
      "local-loop-unavailable",
      `bridge is running on Node ${process.versions.node}, supervisor expects ${expectedShell}.x`,
      { fatal: true },
    );
  }
  const lifecycleId = first.frame.lifecycle_id;

  const turnContext = new AsyncLocalStorage();
  const turnIos = new Map();
  const rememberTurnIo = (runId, io) => {
    if (io) turnIos.set(runId, io);
    else turnIos.delete(runId);
  };
  const frameTransport = createFrameTransport(
    (fields) => turnContext.getStore()?.io ?? turnIos.get(fields?.inference_run_id),
  );
  const inference = createInferenceBridge({ transport: frameTransport });
  const agentTools = createAgentToolsClient({ transport: frameTransport });
  const inferenceClient = createRuntimeInferenceClient({
    inference,
    turnContext,
    onRunIo: rememberTurnIo,
  });
  const adapter = runtime.createByokAgentAdapter({
    inferenceClient,
    agentToolsClient: agentTools,
    sendMessageToAgent: (input) => host.sessions.sendMessageToAgent(input),
    generateImageEnabled: () => turnContext.getStore()?.generateImageEnabled === true,
  });

  const storage = createHostStorage({
    backend: createDurableStorageBackend({
      storageDir: first.frame.storage_dir,
      runtime,
      log,
    }),
  });
  try {
    await storage.recoverLifecycle();
  } catch (error) {
    const frame = encodeFrame({
      protocol_version: PROTOCOL_VERSION,
      type: "error",
      lifecycle_id: lifecycleId,
      code: error.code || "storage-recovery-failed",
      message: String(error.message || "storage recovery failed").slice(0, 4096),
      retry: "new-request",
    });
    process.stdout.write(frame);
    throw protocolError(error.code || "storage-recovery-failed", error.message, { fatal: true });
  }
  const trackedStorage = Object.freeze({
    ...storage,
    async prepareSession(input) {
      const io = bridgeIoContext.getStore();
      const blobResolver = {
        async getBlob({ hash, signal }) {
          if (!io) return { status: "error", message: "no bridge channel for checkpoint blobs" };
          try {
            const response = await io.request(
              "checkpoint_blob",
              { hash, data_base64: "" },
              {
                expectedType: "checkpoint_blob",
                signal,
                timeout: { code: "checkpoint-blob-timeout", retry: "never" },
              },
            );
            if (response.hash !== hash) {
              return { status: "error", message: "checkpoint blob response hash mismatch" };
            }
            if (typeof response.data_base64 !== "string" || response.data_base64.length === 0) {
              return { status: "not_found" };
            }
            return { status: "found", bytes: Buffer.from(response.data_base64, "base64") };
          } catch (error) {
            if (error.code === "checkpoint-blob-missing") {
              return { status: "not_found", message: error.message };
            }
            if (error.code === "checkpoint-blob-timeout") {
              return { status: "timeout", message: error.message };
            }
            return { status: "error", message: error.message };
          }
        },
      };
      return storage.prepareSession({ ...input, blobResolver });
    },
  });
  const host = createSessionHost({
    lifecycleId,
    adapter,
    storageDir: first.frame.storage_dir,
  });
  const bridgeIoContext = new AsyncLocalStorage();
  const staleSessions = new Set();
  const sessionServices = new Map();
  const turnServices = new Map();
  const runServices = new Set();
  const switches = createSwitchService({
    sessions: host.sessions,
    storage: trackedStorage,
    runtime,
    log,
    onSessionClosed(sessionId) {
      staleSessions.add(sessionId);
      sessionServices.delete(sessionId);
    },
  });

  const hostApp = createTransportApplication({
    sessions: host.sessions,
    storage: trackedStorage,
    barrier: switches,
    switches,
  });
  switches.bindHost(hostApp);

  // The reconcile barrier opens and keeps the target hosted session. run.cjs
  // adopts it for the target turn instead of preparing/creating it a second
  // time; every other open still goes through the host.
  const runHost = createRunHost({ host, hostApp, switches });

  const bridgeHost = Object.freeze({
    checkpointBarrier: (frame, io) => bridgeIoContext.run(io, () => hostApp.checkpointBarrier(frame, io)),
    finishModelSwitch: (frame, io) => bridgeIoContext.run(io, () => hostApp.finishModelSwitch(frame, io)),
    closeLifecycle: (reason) => hostApp.closeLifecycle(reason),
  });

  function newRunService() {
    const service = createRunService({
      serveRun: runtime.serveRun,
      createContext: runtime.createContext,
      codecs: {
        AgentClientMessage: runtime.AgentClientMessage,
        AgentServerMessage: runtime.AgentServerMessage,
      },
      host: runHost,
      completionItems: host.completionItems,
      runnerFor: (sessionId, identity) => host.runnerFor(sessionId, identity),
      runInTurnContext: (context, fn) => turnContext.run(context, fn),
      onTurnIo: (runId, io) => {
        if (io) turnIos.set(runId, io);
        else turnIos.delete(runId);
      },
    });
    runServices.add(service);
    return service;
  }

  const primaryRun = newRunService();
  const runRouter = Object.freeze({
    async startTurn(frame, io) {
      let service = sessionServices.get(frame.session_id);
      if (!service || staleSessions.has(frame.session_id)) {
        service = newRunService();
        sessionServices.set(frame.session_id, service);
        staleSessions.delete(frame.session_id);
      }
      return bridgeIoContext.run(io, async () => {
        const result = await service.startTurn(frame, io);
        turnServices.set(result.turnId, service);
        return result;
      });
    },
    async pushClientMessage(frame, io) {
      const service = turnServices.get(frame.turn_id) || primaryRun;
      return service.pushClientMessage(frame, io);
    },
    async cancelRun(frame, io) {
      const service = turnServices.get(frame.turn_id) || primaryRun;
      return service.cancelRun(frame, io);
    },
    async close(reason) {
      await Promise.all([...runServices].map((service) => service.close(reason)));
    },
  });

  const application = createBridgeApplication({
    run: runRouter,
    host: bridgeHost,
    inference: {
      async handleHeartbeat(frame) {
        return inferenceClient.handleHeartbeat(frame);
      },
      async closeLifecycle() {
        return inference.closeLifecycle();
      },
    },
    manifestSha256: manifest.manifestSha256,
    runtimeSha256: manifest.runtimeSha256,
    target: manifest.target,
    async close() {
      await host.sessions.closeLifecycle();
    },
  });

  const bridge = createBridge({
    lifecycleId,
    lock: { fd: lock.fd, ...expected },
    application,
    input: first.rest,
    output: process.stdout,
  });

  return { bridge };
}

if (require.main === module) {
  main()
    .then(async ({ bridge }) => {
      const code = await bridge.run();
      process.exitCode = code;
    })
    .catch((error) => {
      log(`fatal: ${error && error.stack ? error.stack : String(error)}`);
      process.exitCode = 1;
    });
}

module.exports = { main, createRunHost, createSessionHost, createRuntimeInferenceClient };
