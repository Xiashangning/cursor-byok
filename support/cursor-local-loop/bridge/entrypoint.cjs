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
const { createTurnOwner } = require("./turn.cjs");
const { createRunService } = require("./run.cjs");
const { createTransportApplication } = require("./transport.cjs");
const { createHostStorage, createDurableStorageBackend } = require("./storage.cjs");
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
        const rest = (async function* () {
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
        })();
        rest.destroy = () => {
          input.destroy?.();
        };
        return {
          frame,
          frameBytes,
          rest,
        };
      }
    }
  }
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
  const bridgeIoContext = new AsyncLocalStorage();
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
  let turnOwner;
  const adapter = runtime.createByokAgentAdapter({
    inferenceClient,
    agentToolsClient: agentTools,
    sendMessageToAgent: (input) => turnOwner.sessions.sendMessageToAgent(input),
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
  turnOwner = createTurnOwner({
    lifecycleId,
    runtime,
    adapter,
    storageDir: first.frame.storage_dir,
    storage: trackedStorage,
    log,
    createContext: runtime.createContext,
    withIo: (io, fn) => bridgeIoContext.run(io, fn),
    runInTurnContext: (context, fn) => turnContext.run(context, fn),
    onTurnIo: rememberTurnIo,
  });
  const switches = createSwitchService({
    turns: turnOwner,
    storage: trackedStorage,
    runtime,
  });
  const transport = createTransportApplication({
    turns: turnOwner,
    barrier: switches,
    switches,
  });
  const runService = createRunService({
    serveRun: runtime.serveRun,
    createContext: runtime.createContext,
    codecs: {
      AgentClientMessage: runtime.AgentClientMessage,
      AgentServerMessage: runtime.AgentServerMessage,
    },
    turns: turnOwner,
  });

  const application = createBridgeApplication({
    run: runService,
    host: Object.freeze({
      checkpointBarrier: (frame, io) => bridgeIoContext.run(io, () => transport.checkpointBarrier(frame, io)),
      finishModelSwitch: (frame, io) => bridgeIoContext.run(io, () => transport.finishModelSwitch(frame, io)),
      closeLifecycle: (reason) => transport.closeLifecycle(reason),
    }),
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
      turnIos.clear();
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

module.exports = { main, createRuntimeInferenceClient };
