// RunInference frame proxy. It owns invocation identity, cancellation and
// finish semantics; provider execution stays in Rust.
"use strict";

const { protocolError } = require("./protocol.cjs");

const REQUEST_TIMEOUT = { code: "protocol-error", retry: "never", fatal: false };

function isBytes(value) {
  return Buffer.isBuffer(value) || value instanceof Uint8Array;
}

function requireBytes(value, label) {
  if (!isBytes(value)) throw protocolError("protocol-error", `${label} must be Uint8Array`);
  return Buffer.from(value);
}

function assertRunIdentity(run) {
  if (!run || typeof run !== "object") throw protocolError("protocol-error", "inference run identity is required");
  for (const key of ["lifecycleId", "inferenceRunId", "sessionId", "requestId"]) {
    if (typeof run[key] !== "string" || run[key].length === 0) {
      throw protocolError("protocol-error", `inference run.${key} is required`);
    }
  }
}

function createInferenceBridge(options) {
  if (!options?.transport || typeof options.transport !== "object") {
    throw new TypeError("createInferenceBridge requires an explicit transport");
  }
  const { transport } = options;
  for (const method of ["request", "stream"]) {
    if (typeof transport[method] !== "function") {
      throw new TypeError(`inference.transport.${method} must be a function`);
    }
  }
  const runs = new Map();
  const finishedRuns = new Map();
  const invocations = new Map();
  const cancellingInvocations = new Map();
  const MAX_FINISHED_RUNS = 256;

  function rememberFinishedRun(inferenceRunId, resultPromise, run) {
    finishedRuns.set(inferenceRunId, { resultPromise, cancelledWireIds: run?.cancelledWireIds });
    if (finishedRuns.size > MAX_FINISHED_RUNS) {
      finishedRuns.delete(finishedRuns.keys().next().value);
    }
  }

  function invocationKey(runId, wireId) {
    return `${runId}\u0000${wireId}`;
  }

  async function runReady(input) {
    assertRunIdentity(input?.run);
    const request = requireBytes(input.request, "inference run request");
    if (input.context?.modelSelection?.kind !== "local") {
      throw protocolError("protocol-error", "inference run requires a local model selection");
    }
    if (typeof input.context.modelConfigFingerprint !== "string") {
      throw protocolError("protocol-error", "inference run requires a model config fingerprint");
    }
    if (runs.has(input.run.inferenceRunId) || finishedRuns.has(input.run.inferenceRunId)) {
      throw protocolError("protocol-error", "inference run is already ready");
    }
    const response = await transport.request(
      "inference_run_request",
      {
        inference_run_id: input.run.inferenceRunId,
        session_id: input.run.sessionId,
        request_id: input.run.requestId,
        data_base64: request.toString("base64"),
        model_selection: input.context.modelSelection,
        model_config_fingerprint: input.context.modelConfigFingerprint,
      },
      { expectedType: "inference_run_ready", timeout: REQUEST_TIMEOUT, signal: input.signal },
    );
    runs.set(input.run.inferenceRunId, {
      subagentCatalogDescription: response.subagent_catalog_description,
      cancelledWireIds: new Set(),
    });
    return Buffer.from(response.data_base64, "base64");
  }

  async function* invoke(input) {
    assertRunIdentity(input?.run);
    const wireId = input.wireInvocationId;
    if (typeof wireId !== "string" || wireId.length === 0) {
      throw protocolError("protocol-error", "wireInvocationId is required");
    }
    const runId = input.run.inferenceRunId;
    const run = runs.get(runId);
    if (!run) {
      const finished = finishedRuns.has(runId);
      throw protocolError(
        finished ? "invocation-finished" : "invocation-not-found",
        finished ? "inference run is finished" : "inference run is not ready",
      );
    }
    const key = invocationKey(runId, wireId);
    if (invocations.has(key)) {
      throw protocolError("protocol-error", "wire invocation id is already in use in this run");
    }
    const controller = new AbortController();
    const onAbort = () => controller.abort();
    if (input.signal) {
      if (input.signal.aborted) controller.abort();
      else input.signal.addEventListener("abort", onAbort, { once: true });
    }
    const record = { wireId, runId, run, controller, cancelled: false };
    invocations.set(key, record);
    let stream;
    let streamEnded = false;
    try {
      stream = transport.stream(
        "inference_invoke",
        {
          inference_run_id: input.run.inferenceRunId,
          wire_invocation_id: wireId,
          data_base64: requireBytes(input.request, "inference invoke request").toString("base64"),
        },
        controller.signal,
        { expectedType: "inference_stream" },
      );
      for await (const frame of stream) {
        if (record.cancelled) break;
        yield Buffer.from(frame.data_base64, "base64");
      }
      streamEnded = !record.cancelled;
    } finally {
      input.signal?.removeEventListener("abort", onAbort);
      if (!streamEnded) stream?.close?.("inference invocation closed");
      invocations.delete(key);
    }
  }

  async function cancelInvocation(input) {
    assertRunIdentity(input?.run);
    const wireId = input.wireInvocationId;
    if (typeof wireId !== "string" || wireId.length === 0) {
      throw protocolError("invocation-not-found", "wireInvocationId is required");
    }
    const key = invocationKey(input.run.inferenceRunId, wireId);
    const run = runs.get(input.run.inferenceRunId) ?? finishedRuns.get(input.run.inferenceRunId);
    if (run?.cancelledWireIds?.has(wireId)) {
      return { wireInvocationId: wireId, status: "already_cancelled" };
    }
    const pending = cancellingInvocations.get(key);
    if (pending) return pending;
    const record = invocations.get(key);
    if (!record) throw protocolError("invocation-not-found", "wire invocation is not active");
    const promise = cancelInvocationInner(record);
    const tracked = promise.then(
      (result) => {
        cancellingInvocations.delete(key);
        return result;
      },
      (error) => {
        cancellingInvocations.delete(key);
        throw error;
      },
    );
    cancellingInvocations.set(key, tracked);
    return tracked;
  }

  async function cancelInvocationInner(record) {
    const response = await transport.request(
      "inference_cancel",
      {
        inference_run_id: record.runId,
        wire_invocation_id: record.wireId,
      },
      { expectedType: "inference_cancel_result", timeout: REQUEST_TIMEOUT },
    );
    record.cancelled = true;
    record.run.cancelledWireIds.add(record.wireId);
    record.controller.abort();
    return { wireInvocationId: record.wireId, status: response.status };
  }

  async function finishRun(input, finishMessage) {
    assertRunIdentity(input);
    const remembered = finishedRuns.get(input.inferenceRunId);
    if (remembered) return remembered.resultPromise;
    const run = runs.get(input.inferenceRunId);
    const owned = [...invocations.values()].filter((record) => record.runId === input.inferenceRunId);
    for (const record of owned) {
      record.cancelled = true;
      record.controller.abort();
    }
    const resultPromise = (async () => {
      const response = await transport.request(
        "inference_finish",
        {
          inference_run_id: input.inferenceRunId,
          data_base64: Buffer.from(finishMessage?.toBinary?.() ?? []).toString("base64"),
        },
        { expectedType: "inference_finish_result", timeout: REQUEST_TIMEOUT },
      );
      for (const record of owned) record.run.cancelledWireIds.add(record.wireId);
      return {
        inferenceRunId: input.inferenceRunId,
        status: response.status,
        cancelledInvocationIds: response.cancelled_invocation_ids,
      };
    })();
    runs.delete(input.inferenceRunId);
    rememberFinishedRun(input.inferenceRunId, resultPromise, run);
    return resultPromise;
  }

  function subagentCatalogDescription(inferenceRunId) {
    return runs.get(inferenceRunId)?.subagentCatalogDescription;
  }

  async function closeLifecycle() {
    for (const record of invocations.values()) {
      record.cancelled = true;
      record.controller.abort();
    }
    invocations.clear();
    runs.clear();
    finishedRuns.clear();
    cancellingInvocations.clear();
  }

  return Object.freeze({
    runReady,
    invoke,
    cancelInvocation,
    finishRun,
    subagentCatalogDescription,
    closeLifecycle,
  });
}

module.exports = Object.freeze({ createInferenceBridge });
