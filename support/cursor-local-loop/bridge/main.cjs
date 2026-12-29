"use strict";

const fs = require("node:fs");
const {
  PROTOCOL_VERSION,
  MAX_QUEUE_FRAMES,
  MAX_QUEUE_BYTES,
  FrameReader,
  FrameWriter,
  CorrelationMap,
  BoundedQueue,
  BridgeProtocolError,
  protocolError,
  bridgeError,
  truncateUtf8,
} = require("./protocol.cjs");

const CLIENT_VERSION = "3.27.22";
const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const DEFAULT_CLOSE_TIMEOUT_MS = 30_000;
const SHUTDOWN_CLOSE_TIMEOUT_MS = 7_000;
const DEFAULT_REQUEST_TIMEOUT_MS = 30_000;

const APPLICATION_METHODS = {
  run: ["startTurn", "pushClientMessage", "cancelRun", "close"],
  host: ["checkpointBarrier", "finishModelSwitch", "closeLifecycle"],
};

function createBridgeApplication(dependencies) {
  if (!dependencies || typeof dependencies !== "object") {
    throw new TypeError("createBridgeApplication requires explicit run/host implementations");
  }
  for (const [name, methods] of Object.entries(APPLICATION_METHODS)) {
    const implementation = dependencies[name];
    if (!implementation || typeof implementation !== "object") {
      throw new TypeError(`createBridgeApplication requires an explicit ${name} implementation`);
    }
    for (const method of methods) {
      if (typeof implementation[method] !== "function") {
        throw new TypeError(`${name}.${method} must be a function`);
      }
    }
  }
  if (typeof dependencies.manifestSha256 !== "string" || !/^[0-9a-f]{64}$/.test(dependencies.manifestSha256)) {
    throw new TypeError("createBridgeApplication requires manifestSha256");
  }
  if (typeof dependencies.runtimeSha256 !== "string" || !/^[0-9a-f]{64}$/.test(dependencies.runtimeSha256)) {
    throw new TypeError("createBridgeApplication requires runtimeSha256");
  }
  if (typeof dependencies.target !== "string" || dependencies.target.length === 0) {
    throw new TypeError("createBridgeApplication requires target");
  }
  if (typeof dependencies.close !== "function") {
    throw new TypeError("createBridgeApplication requires close(reason)");
  }
  if (dependencies.inference !== undefined) {
    if (typeof dependencies.inference !== "object") throw new TypeError("inference must be an object");
    for (const method of ["handleHeartbeat", "closeLifecycle"]) {
      if (typeof dependencies.inference[method] !== "function") {
        throw new TypeError(`inference.${method} must be a function`);
      }
    }
  }
  return Object.freeze({ ...dependencies });
}

function isLifecycleId(value) {
  return typeof value === "string" && UUID_V4.test(value);
}

function assertLifecycleId(lifecycleId) {
  if (!isLifecycleId(lifecycleId)) {
    throw new TypeError("bridge lifecycle_id must be a canonical UUID v4");
  }
}

function assertInheritedLock(fd, expected) {
  if (!Number.isInteger(fd) || fd < 0) {
    throw protocolError("local-loop-unavailable", "missing inherited local-loop lock fd");
  }
  let stats;
  try {
    stats = fs.fstatSync(fd);
  } catch (error) {
    throw protocolError("local-loop-unavailable", `inherited lock fd is invalid: ${error.message}`);
  }
  if (!stats.isFile()) {
    throw protocolError("local-loop-unavailable", "inherited lock fd is not a regular file");
  }
  const actual = { dev: String(stats.dev), ino: String(stats.ino) };
  if (expected) {
    if (expected.dev === undefined || expected.ino === undefined) {
      throw protocolError("local-loop-unavailable", "inherited lock identity is incomplete");
    }
    if (String(expected.dev) !== actual.dev || String(expected.ino) !== actual.ino) {
      throw protocolError("local-loop-unavailable", "inherited lock fd does not match the supervisor identity");
    }
  }
  return actual;
}

function redirectConsoleToStderr() {
  const original = { log: console.log, info: console.info };
  const write = (...args) => process.stderr.write(`${args.map(String).join(" ")}\n`);
  console.log = write;
  console.info = write;
  return () => {
    console.log = original.log;
    console.info = original.info;
  };
}

function normalizeError(error) {
  if (error instanceof BridgeProtocolError) return error;
  return protocolError("protocol-error", error instanceof Error ? error.message : String(error), { fatal: true });
}

function associationOf(frame) {
  if (!frame) return {};
  const association = {};
  for (const key of ["request_id", "turn_id", "correlation_id", "switch_id", "switch_revision"]) {
    if (frame[key] !== undefined && frame[key] !== null) association[key] = frame[key];
  }
  return association;
}

class Bridge {
  constructor(options) {
    assertLifecycleId(options.lifecycleId);
    if (!options.lock || !Number.isInteger(options.lock.fd)) {
      throw new TypeError("createBridge requires the inherited lock descriptor");
    }
    assertInheritedLock(options.lock.fd, options.lock);
    this.application = options.application;
    this.lifecycleId = options.lifecycleId;
    this.target = options.application.target;
    this.input = options.input;
    this.output = options.output;
    this.logger = options.logger || ((line) => process.stderr.write(`${line}\n`));
    this.reader = new FrameReader({ direction: "R2N" });
    this.writer = new FrameWriter({
      stream: options.output,
      direction: "N2R",
      timeoutMs: options.writeTimeoutMs,
      maxFrames: options.maxQueueFrames,
      maxBytes: options.maxQueueBytes,
    });
    this.responses = new CorrelationMap({ maxPending: options.maxPendingResponses });
    this.tasks = new BoundedQueue({
      maxItems: options.maxQueueFrames,
      maxBytes: options.maxQueueBytes,
      timeoutMs: options.writeTimeoutMs,
    });
    this.phase = "awaiting-hello";
    this.closePromise = null;
    this.closeTimeoutMs = options.closeTimeoutMs || DEFAULT_CLOSE_TIMEOUT_MS;
    this.requestTimeoutMs = options.requestTimeoutMs || DEFAULT_REQUEST_TIMEOUT_MS;
    this.dispatchPromise = null;
    this.switchTasks = new Set();
    this.maxSwitchTasks = options.maxQueueFrames ?? MAX_QUEUE_FRAMES;
    this.fatalError = null;
    this.readWaiter = null;
    this.inputIterator = null;
    this.restoreConsole = null;
  }

  async send(type, fields = {}) {
    await this.writer.write({
      protocol_version: PROTOCOL_VERSION,
      type,
      lifecycle_id: this.lifecycleId,
      ...fields,
    });
  }

  async sendError(error, frame = null) {
    const normalized = normalizeError(error);
    try {
      await this.send("error", {
        code: normalized.code,
        message: truncateUtf8(normalized.message),
        retry: normalized.retry,
        ...associationOf(frame),
      });
    } catch (writeError) {
      this.logger(`bridge: failed to write error frame: ${writeError.message}`);
    }
    return normalized;
  }

  request(type, fields = {}, options = {}) {
    if (this.phase !== "running" || this.closePromise) {
      throw protocolError("shutdown-in-progress", "bridge is not accepting new requests");
    }
    if (options.signal?.aborted) {
      throw protocolError("request-cancelled", "request was cancelled before send");
    }
    const correlationId = this.responses.allocate();
    const expectedType = options.expectedType || type;
    const timeout = options.timeout || {};
    const signal = options.signal;
    const state = { timer: null, settled: false };
    const deferred = Promise.withResolvers();
    const cancelPeer = () => {
      if (!state.settled && options.cancelType) {
        void this.send(options.cancelType, { request_correlation_id: correlationId }).catch((error) => {
          this.logger(`bridge: cancellation ${correlationId} failed: ${error.message}`);
        });
      }
    };
    const onAbort = () => {
      cancelPeer();
      this.responses.cancel(correlationId, protocolError("request-cancelled", "request was cancelled"));
    };
    const finish = (callback) => {
      if (state.settled) return;
      state.settled = true;
      clearTimeout(state.timer);
      signal?.removeEventListener?.("abort", onAbort);
      callback();
    };
    this.responses.register(correlationId, {
      expectedType,
      mode: "once",
      resolve: (frame) => finish(() => deferred.resolve(frame)),
      reject: (error) => finish(() => deferred.reject(error)),
    });
    if (options.timeoutMs !== null) state.timer = setTimeout(() => {
      cancelPeer();
      this.responses.pending.delete(correlationId);
      finish(() =>
        deferred.reject(
          protocolError(timeout.code || "protocol-error", `response ${expectedType} timed out`, {
            retry: timeout.retry || "never",
            fatal: timeout.fatal === true,
          }),
        ),
      );
    }, options.timeoutMs ?? this.requestTimeoutMs);
    signal?.addEventListener?.("abort", onAbort, { once: true });
    this.send(type, { correlation_id: correlationId, ...fields }).catch((error) => {
      this.responses.cancel(correlationId, error);
    });
    return deferred.promise;
  }

  openStream(type, fields = {}, options = {}) {
    if (this.phase !== "running" || this.closePromise) {
      throw protocolError("shutdown-in-progress", "bridge is not accepting new streams");
    }
    const signal = options.signal;
    if (signal?.aborted) {
      throw protocolError("request-cancelled", "stream was cancelled before send");
    }
    const correlationId = this.responses.allocate();
    const queue = new BoundedQueue({ maxItems: MAX_QUEUE_FRAMES, maxBytes: MAX_QUEUE_BYTES });
    const expectedType = options.expectedType || type;
    const state = { settled: false };
    const admissions = new Set();
    const onAbort = () => cancel(protocolError("request-cancelled", "stream was cancelled"));
    const finish = (callback) => {
      if (state.settled) return;
      state.settled = true;
      signal?.removeEventListener?.("abort", onAbort);
      callback();
    };
    const cancel = (error) => {
      if (state.settled) return;
      if (!this.responses.cancel(correlationId, error)) finish(() => queue.fail(error));
    };
    this.responses.register(correlationId, {
      expectedType,
      mode: "stream",
      onFrame: (frame) => {
        const admission = queue.push(frame, frame.frameBytes || 1);
        admissions.add(admission);
        void admission.then(() => admissions.delete(admission), (error) => {
          admissions.delete(admission);
          if (state.settled) return;
          const normalized = normalizeError(error);
          cancel(normalized);
          this.#fail(normalized);
        });
      },
      // An end frame can arrive while earlier frames still await queue capacity.
      // Closing immediately rejects those frames and truncates a valid stream.
      onEnd: () => {
        void Promise.all(admissions).then(
          () => finish(() => queue.finish()),
          (error) => finish(() => queue.fail(error)),
        );
      },
      onError: (error) => {
        finish(() => {
          queue.fail(error);
          this.logger(`bridge: stream ${correlationId} failed: ${error.message}`);
        });
      },
    });
    signal?.addEventListener?.("abort", onAbort, { once: true });
    this.send(type, { correlation_id: correlationId, ...fields }).catch(cancel);
    return {
      correlationId,
      async *[Symbol.asyncIterator]() {
        for (;;) {
          const frame = await queue.shift();
          if (frame === null) return;
          yield frame;
        }
      },
      close: (reason) => {
        cancel(protocolError("request-cancelled", reason || "stream closed"));
      },
    };
  }

  #fail(error) {
    this.fatalError = normalizeError(error);
    this.tasks.close();
    const waiter = this.readWaiter;
    this.readWaiter = null;
    waiter?.resolve({ fatal: true });
    this.inputIterator?.return?.().catch(() => {});
    this.input.destroy?.();
  }

  #io() {
    return {
      lifecycleId: this.lifecycleId,
      send: (type, fields) => this.send(type, fields),
      sendError: (error, frame) => this.sendError(error, frame),
      request: (type, fields, options) => this.request(type, fields, options),
      openStream: (type, fields, options) => this.openStream(type, fields, options),
      fail: (error) => this.#fail(error),
      logger: this.logger,
    };
  }

  #handleHello(frame) {
    if (frame.lifecycle_id !== this.lifecycleId) {
      throw protocolError("lifecycle-mismatch", "hello belongs to another lifecycle", { fatal: true });
    }
    if (frame.client_version !== CLIENT_VERSION) {
      throw protocolError("protocol-error", `unsupported client version ${frame.client_version}`, {
        fatal: true,
      });
    }
    if (frame.target !== this.target) {
      throw protocolError("protocol-error", `unsupported target ${frame.target}`, { fatal: true });
    }
    if (frame.runtime_sha256 !== this.application.runtimeSha256) {
      throw protocolError("protocol-error", "runtime hash does not match the extracted runtime", {
        fatal: true,
      });
    }
    if (frame.manifest_sha256 !== this.application.manifestSha256) {
      throw protocolError("protocol-error", "manifest hash does not match the extracted manifest", {
        fatal: true,
      });
    }
    this.phase = "running";
    return this.send("hello_ready", {
      client_version: CLIENT_VERSION,
      target: this.target,
      manifest_sha256: this.application.manifestSha256,
    });
  }

  async #dispatch(frame) {
    if (frame.type === "hello") {
      throw protocolError("protocol-error", "hello is handled before dispatch", { fatal: true });
    }
    const io = this.#io();
    switch (frame.type) {
      case "run_request":
        await this.application.run.startTurn(frame, io);
        return;
      case "client_message":
        await this.application.run.pushClientMessage(frame, io);
        return;
      case "run_cancel":
        await this.application.run.cancelRun(frame, io);
        return;
      case "checkpoint_barrier":
        await this.application.host.checkpointBarrier(frame, io);
        return;
      case "finish_model_switch":
        await this.application.host.finishModelSwitch(frame, io);
        return;
      case "inference_heartbeat":
        await this.application.inference?.handleHeartbeat(frame, io);
        return;
      default:
        throw protocolError("unknown-frame", `no handler for frame type ${frame.type}`);
    }
  }

  async #handleTask(frame) {
    try {
      await this.#dispatch(frame);
    } catch (error) {
      const normalized = normalizeError(error);
      await this.sendError(normalized, frame);
      if (normalized.fatal) this.#fail(normalized);
    }
  }

  async #dispatchLoop() {
    for (;;) {
      const frame = await this.tasks.shift();
      if (frame === null) return;
      if (frame.type === "finish_model_switch") {
        if (this.switchTasks.size >= this.maxSwitchTasks) {
          this.#fail(protocolError("queue-overflow", "too many pending model switches", { fatal: true }));
          return;
        }
        // The switch awaits native checkpoint writes, whose KV replies arrive
        // as ordinary client_message frames on this same dispatcher.
        const task = this.#handleTask(frame).catch(error => this.#fail(error));
        this.switchTasks.add(task);
        void task.then(() => this.switchTasks.delete(task));
      } else {
        await this.#handleTask(frame);
      }
      if (this.fatalError) return;
    }
  }

  #deliverResponse(frame) {
    const outcome = this.responses.deliver(frame.response_to, frame);
    if (outcome.status === "stale") {
      this.logger(`bridge: dropping stale response ${frame.response_to}`);
    }
  }

  #handlePeerError(frame) {
    if (frame.correlation_id !== undefined) {
      const error = protocolError(frame.code, frame.message, { retry: frame.retry });
      if (this.responses.cancel(frame.correlation_id, error)) {
        this.logger(`bridge: peer error ${frame.code} settled correlation ${frame.correlation_id}`);
        return;
      }
    }
    this.logger(`bridge: peer error ${frame.code}: ${frame.message}`);
  }

  async #closeAll(reason, timeoutMs = this.closeTimeoutMs) {
    let closeError = null;
    const capture = (error) => {
      if (!closeError) closeError = normalizeError(error);
    };
    const bounded = timeoutMs < this.closeTimeoutMs;
    const started = Date.now();
    const remaining = () => Math.max(1, timeoutMs - (Date.now() - started));
    const withDeadline = async (ms, start) => {
      let timer = null;
      const deadline = new Promise((_resolve, reject) => {
        timer = setTimeout(
          () => reject(protocolError("protocol-error", "bridge dispatch did not settle during close", {
            fatal: true,
          })),
          Math.max(1, ms),
        );
        timer.unref?.();
      });
      try {
        return await Promise.race([Promise.resolve().then(start), deadline]);
      } catch (error) {
        capture(error);
        return undefined;
      } finally {
        if (timer) clearTimeout(timer);
      }
    };
    let initialTurns = [];
    if (typeof this.application.run.activeTurnSummary === "function") {
      try {
        initialTurns = this.application.run.activeTurnSummary();
      } catch {
        initialTurns = [];
      }
    }
    let turns = [];
    const dispatchPromise = this.dispatchPromise || Promise.resolve();
    const settleQuietly = async (ms, promise) => {
      let timer = null;
      const timeout = new Promise((resolve) => {
        timer = setTimeout(() => resolve(false), Math.max(1, ms));
        timer.unref?.();
      });
      try {
        return await Promise.race([promise.then(() => true), timeout]);
      } finally {
        if (timer) clearTimeout(timer);
      }
    };
    const earlyDispatch = await settleQuietly(
      Math.min(bounded ? 100 : 250, remaining()),
      dispatchPromise,
    );
    const cleanupReserve = bounded ? Math.min(750, Math.max(1, remaining())) : 0;
    const runBudget = bounded
      ? Math.min(5_500, Math.max(1, remaining() - cleanupReserve))
      : Math.max(1, remaining());
    const runTimeout = Math.max(1, runBudget - (bounded ? 200 : 0));
    const runResult = await withDeadline(runBudget, () =>
      this.application.run.close(reason, { timeoutMs: runTimeout }));
    if (initialTurns.length > 0) turns = initialTurns;
    else if (runResult && Array.isArray(runResult.turns)) turns = runResult.turns;
    if (!earlyDispatch) {
      const dispatchWait = bounded
        ? Math.min(500, Math.max(1, remaining() - cleanupReserve))
        : Math.max(1, remaining());
      await withDeadline(dispatchWait, () => dispatchPromise);
    }
    const switchBudget = Math.max(1, remaining() - cleanupReserve);
    await withDeadline(switchBudget, () => Promise.all(this.switchTasks));
    const cleanupBudget = Math.max(1, remaining());
    const cleanupStarted = Date.now();
    const cleanupRemaining = () => Math.max(1, cleanupBudget - (Date.now() - cleanupStarted));
    await withDeadline(cleanupRemaining(), () => this.application.host.closeLifecycle(reason));
    await withDeadline(cleanupRemaining(), () => this.application.inference?.closeLifecycle(reason));
    await withDeadline(cleanupRemaining(), () => this.application.close(reason));
    const unsettled = turns.some((turn) => turn.settlement !== "settled");
    const nonDrained = turns.some((turn) =>
      turn.drain_status === "timeout" || turn.drain_status === "disconnected");
    if (closeError || unsettled) {
      const source = closeError || protocolError("protocol-error", "one or more turns did not settle during shutdown");
      return {
        status: "failed",
        turns,
        error: bridgeError(source.code || "shutdown-failed", source.message || "shutdown failed", source.retry || "never"),
      };
    }
    if (nonDrained) {
      const code = turns.some((turn) => turn.drain_status === "timeout")
        ? "exec-drain-timeout" : "client-disconnected";
      return {
        status: "forced",
        turns,
        error: bridgeError(code, "shutdown finished with non-drained turns", "never"),
      };
    }
    return { status: "clean", turns, error: null };
  }

  #startClose(reason, closeWriter, options = {}) {
    if (this.closePromise) return this.closePromise;
    this.phase = "closing";
    this.tasks.finish();
    this.application.run.beginClose?.();
    this.responses.rejectAll(protocolError("shutdown-in-progress", "bridge closed"));
    const timeoutMs = Math.min(this.closeTimeoutMs, options.timeoutMs ?? this.closeTimeoutMs);
    this.closePromise = (async () => {
      const outcome = await this.#closeAll(reason, timeoutMs);
      this.closeOutcome = outcome;
      if (closeWriter && outcome.status !== "failed") this.writer.close();
      this.phase = "closed";
      return outcome;
    })();
    return this.closePromise;
  }

  async close(reason = { code: "lifecycle-ended", message: "bridge closing" }, options = {}) {
    const outcome = await this.#startClose(reason, options.closeWriter !== false, options);
    if (outcome.status === "failed") {
      throw protocolError(outcome.error?.code || "shutdown-failed", outcome.error?.message || "bridge close failed", {
        retry: outcome.error?.retry || "never",
      });
    }
    return outcome;
  }

  async shutdown(reason, responseTo) {
    const outcome = await this.#startClose(reason, false, { timeoutMs: SHUTDOWN_CLOSE_TIMEOUT_MS });
    await this.send("shutdown_ack", {
      response_to: responseTo,
      status: outcome.status,
      turns: outcome.turns,
      error: outcome.error,
    });
    this.writer.close();
  }

  // A single read slot: fatal settles only the read that is currently
  // blocking, never reactions left behind by earlier reads.
  #readInput() {
    const waiter = Promise.withResolvers();
    this.readWaiter = waiter;
    this.inputIterator.next().then(
      (value) => {
        if (this.readWaiter === waiter) this.readWaiter = null;
        waiter.resolve(value);
      },
      (error) => {
        if (this.readWaiter === waiter) this.readWaiter = null;
        waiter.reject(error);
      },
    );
    return waiter.promise;
  }

  async run() {
    this.restoreConsole = redirectConsoleToStderr();
    this.dispatchPromise = this.#dispatchLoop();
    this.inputIterator = this.input[Symbol.asyncIterator]();
    try {
      for (;;) {
        if (this.fatalError) break;
        const next = await this.#readInput();
        if (next.fatal || this.fatalError) break;
        if (next.done) break;
        const chunk = next.value;
        this.reader.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
        for (;;) {
          let frame;
          try {
            frame = this.reader.next();
          } catch (error) {
            const normalized = normalizeError(error);
            if (normalized.code === "unknown-frame") {
              await this.sendError(normalized);
              continue;
            }
            throw normalized;
          }
          if (frame === null) break;
          if (frame.type === "hello") {
            if (this.phase !== "awaiting-hello") {
              throw protocolError("protocol-error", "hello accepted only once", { fatal: true });
            }
            await this.#handleHello(frame);
            continue;
          }
          if (this.phase === "awaiting-hello") {
            throw protocolError("protocol-error", "the first frame must be hello", { fatal: true });
          }
          if (frame.lifecycle_id !== this.lifecycleId) {
            this.logger(`bridge: dropping frame from another lifecycle: ${frame.type}`);
            continue;
          }
          if (frame.type === "shutdown") {
            await this.shutdown(frame.reason, frame.correlation_id);
            return this.fatalError || this.closeOutcome?.status === "failed" ? 1 : 0;
          }
          if (frame.response_to !== undefined) {
            this.#deliverResponse(frame);
            continue;
          }
          if (frame.type === "error") {
            this.#handlePeerError(frame);
            continue;
          }
          await this.tasks.push(frame, frame.frameBytes || 1);
          if (this.fatalError) break;
        }
      }
      if (this.fatalError) {
        await this.close({ code: "lifecycle-ended", message: this.fatalError.message });
        return 1;
      }
      this.reader.end();
      await this.close({ code: "lifecycle-ended", message: "stdin closed" });
      return this.fatalError ? 1 : 0;
    } catch (error) {
      const normalized = await this.sendError(error);
      try {
        await this.close({ code: "lifecycle-ended", message: normalized.message });
      } catch (closeError) {
        this.logger(`bridge: close failed after protocol error: ${closeError.message}`);
      }
      return 1;
    } finally {
      this.tasks.close();
      try {
        this.inputIterator?.return?.().catch(() => {});
      } catch {}
      if (this.closeOutcome?.status === "failed") {
        this.dispatchPromise?.catch(() => {});
      } else {
        await this.dispatchPromise?.catch(() => {});
      }
      this.writer.close();
      this.restoreConsole?.();
      this.restoreConsole = null;
    }
  }
}

function createBridge(options) {
  if (!options || typeof options !== "object") throw new TypeError("createBridge requires options");
  if (!options.input || typeof options.input[Symbol.asyncIterator] !== "function") {
    throw new TypeError("createBridge requires an async-iterable input");
  }
  if (!options.output || typeof options.output.write !== "function") {
    throw new TypeError("createBridge requires a writable output");
  }
  return new Bridge(options);
}

module.exports = Object.freeze({
  CLIENT_VERSION,
  createBridgeApplication,
  createBridge,
  assertInheritedLock,
  isLifecycleId,
});
