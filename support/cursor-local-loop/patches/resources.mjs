// Per-turn resource leases for the Local host.
//
// The bridge binds the serveRun turn's real RemoteResourceAccessor for exactly
// one request/turn and releases it before the terminal frame. The hosted
// session only keeps this provider delegate; it never captures the first
// turn's managers. A lease reports timeout/unknown honestly instead of
// pretending that pending Exec work drained.
"use strict";

import protocol from "../bridge/protocol.cjs";

const { protocolError } = protocol;

// Shares serveRun's HOST_CANCEL_DRAIN_MS budget from the instant of abort.
const DEFAULT_DRAIN_TIMEOUT_MS = 5_000;

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function pendingIds(record) {
  return [...new Set(record.pendingExecIds())].sort((left, right) => Number(left) - Number(right));
}

function createResourceProvider(options = {}) {
  const drainTimeoutMs = options.drainTimeoutMs ?? DEFAULT_DRAIN_TIMEOUT_MS;
  const assertOpen = options.assertOpen || (() => {});
  const leases = new Map();

  async function acquireTurnLease(input) {
    if (!input?.session || typeof input.session.sessionId !== "string") {
      throw protocolError("protocol-error", "a turn lease requires a hosted session");
    }
    if (!input.accessor || typeof input.accessor.get !== "function") {
      throw protocolError("protocol-error", "a turn lease requires this turn's resource accessor");
    }
    if (typeof input.requestId !== "string" || typeof input.turnId !== "string") {
      throw protocolError("protocol-error", "a turn lease requires request and turn ids");
    }
    if (typeof input.pendingExecIds !== "function") {
      throw protocolError("protocol-error", "a turn lease requires pendingExecIds");
    }
    assertOpen();
    const sessionId = input.session.sessionId;
    const existing = leases.get(sessionId);
    if (existing && !existing.released) {
      throw protocolError("protocol-error", "session already has an active resource lease");
    }
    const record = {
      sessionId,
      requestId: input.requestId,
      turnId: input.turnId,
      accessor: input.accessor,
      pendingExecIds: input.pendingExecIds,
      released: false,
      cancelled: null,
      cancelledAt: null,
      removeAbortListener: null,
    };
    const onAbort = () => { record.cancelledAt ??= Date.now(); };
    if (input.signal?.aborted) onAbort();
    else input.signal?.addEventListener("abort", onAbort, { once: true });
    record.removeAbortListener = () => input.signal?.removeEventListener("abort", onAbort);
    leases.set(sessionId, record);
    return Object.freeze({
      resources: record.accessor,
      async cancel(reason) {
        if (!record.released && (record.cancelled === null || reason?.code === "client-disconnected")) {
          record.cancelled = reason || { code: "user", message: "cancelled" };
          record.cancelledAt ??= Date.now();
        }
      },
      async drain() {
        const drainStarted = Date.now();
        for (;;) {
          const pending = pendingIds(record);
          if (pending.length === 0) return { status: "drained", pendingExecIds: [] };
          if (record.cancelled?.code === "client-disconnected") {
            return { status: "disconnected", pendingExecIds: pending };
          }
          const deadline = Math.min(
            drainStarted + drainTimeoutMs,
            record.cancelledAt === null ? Infinity : record.cancelledAt + drainTimeoutMs,
          );
          if (Date.now() >= deadline) return { status: "timeout", pendingExecIds: pending };
          await sleep(Math.min(10, Math.max(1, deadline - Date.now())));
        }
      },
      async release() {
        if (record.released) return;
        record.released = true;
        record.removeAbortListener();
        if (leases.get(sessionId) === record) leases.delete(sessionId);
      },
    });
  }

  function releaseSession(sessionId, reason) {
    const record = leases.get(sessionId);
    if (!record || record.released) return Promise.resolve();
    record.cancelled = record.cancelled || reason;
    record.released = true;
    record.removeAbortListener();
    leases.delete(sessionId);
    return Promise.resolve();
  }

  function releaseAll(reason) {
    for (const record of [...leases.values()]) {
      if (record.released) continue;
      record.cancelled = record.cancelled || reason;
      record.released = true;
      record.removeAbortListener();
      if (leases.get(record.sessionId) === record) leases.delete(record.sessionId);
    }
    return Promise.resolve();
  }

  return { acquireTurnLease, releaseSession, releaseAll };
}

export { createResourceProvider };