// AgentClientMessage <-> serveRun adapter. HostTurn lifecycle, admission,
// resources, cancellation, settlement, and close are owned by turn.cjs.
"use strict";

const { createTurnOwner } = require("./turn.cjs");
const { protocolError } = require("./protocol.cjs");

function messageCase(message) {
  return message?.message?.case || "none";
}

function nestedMessageCase(message) {
  return message?.message?.value?.message?.case || "none";
}

function cancelSubagentAction(message) {
  if (message?.message?.case !== "conversationAction") return null;
  const action = message.message.value.action;
  return action?.case === "cancelSubagentAction" ? action : null;
}

function assertCodecs(codecs) {
  for (const name of ["AgentClientMessage", "AgentServerMessage"]) {
    if (!codecs || typeof codecs[name]?.fromBinary !== "function" || typeof codecs[name]?.prototype?.toBinary !== "function") {
      throw new TypeError(`createRunService requires the real ${name} codec`);
    }
  }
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

function createRunService(options) {
  if (!options || typeof options.serveRun !== "function") {
    throw new TypeError("createRunService requires the real serveRun export");
  }
  if (typeof options.createContext !== "function") {
    throw new TypeError("createRunService requires the real runtime.createContext");
  }
  assertCodecs(options.codecs);
  const { serveRun, createContext, codecs } = options;
  const getPrivacyMode = options.getPrivacyMode || (() => options.PrivacyMode?.UNSPECIFIED ?? 0);
  const logger = options.logger || ((line) => process.stderr.write(`${line}\n`));
  const owner = options.turns ?? createTurnOwner({
    lifecycleId: options.lifecycleId ?? "local-loop-run",
    runtime: options.runtime,
    log: options.logger,
    host: options.host,
    sessions: options.sessions,
    storage: options.storage,
    adapter: options.adapter,
    hostedSessionRunner: options.hostedSessionRunner,
    runnerFor: options.runnerFor,
    completionItems: options.completionItems,
    createContext,
    withIo: options.withIo,
    runInTurnContext: options.runInTurnContext,
    onTurnIo: options.onTurnIo,
    resourceDrainTimeoutMs: options.resourceDrainTimeoutMs,
    maxQueueItems: options.maxQueueItems,
    maxQueueBytes: options.maxQueueBytes,
    queueTimeoutMs: options.queueTimeoutMs,
    closeTimeoutMs: options.closeTimeoutMs,
    onResourceChange: options.onResourceChange,
    storageDir: options.storageDir,
    desktopBridge: options.desktopBridge,
    backgroundShells: options.backgroundShells,
  });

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

  async function executeTurn(turn) {
    const stream = serveRun(servicesFor(turn), turn.requests, contextFor(turn));
    for await (const message of stream) {
      if (!(message instanceof codecs.AgentServerMessage)) {
        throw protocolError("protocol-error", "serveRun yielded a non AgentServerMessage", { fatal: true });
      }
      const currentMessageCase = messageCase(message);
      const currentNestedCase = nestedMessageCase(message);
      if (
        turn.runRequest.action?.action?.case === "summarizeAction" &&
        currentMessageCase === "interactionUpdate" &&
        currentNestedCase === "turnEnded"
      ) {
        continue;
      }
      const thinkingText = thinkingDeltaText(message);
      if (thinkingText !== null) {
        if (thinkingText.length === 0) continue;
        turn.thinkingPhaseHasText = true;
      }
      if (currentMessageCase === "interactionUpdate" && currentNestedCase === "thinkingCompleted") {
        if (!turn.thinkingPhaseHasText) continue;
        turn.thinkingPhaseHasText = false;
      }
      turn.receipts?.observe(message.message);
      const bytes = message.toBinary();
      const exec = serverExecEvent(message);
      if (exec) {
        if (exec.pending) turn.pendingExec.add(exec.id);
        await owner.emitExecEvent(turn, "to_client", bytes);
      }
      await owner.emitServerMessage(turn, bytes);
    }
  }

  const api = {
    async startTurn(frame, io) {
      if (owner.isClosing()) {
        return owner.rejectAdmission(frame, io, protocolError("shutdown-in-progress", "run service is closing"));
      }
      let message;
      let runRequest;
      let context;
      try {
        message = codecs.AgentClientMessage.fromBinary(Buffer.from(frame.data_base64, "base64"));
        if (message.message?.case !== "runRequest") {
          throw protocolError("protocol-error", "the first turn message must be a runRequest");
        }
        runRequest = message.message.value;
        if (!runRequest.conversationState) {
          throw protocolError("protocol-error", "run request has no conversation state");
        }
        if (!runRequest.action) throw protocolError("protocol-error", "run request has no action");
        context = createContext();
      } catch (error) {
        return owner.rejectAdmission(frame, io, error);
      }
      return owner.admitLocalTurn({ frame, io, message, runRequest, adapter: api, context });
    },

    async pushClientMessage(frame, io) {
      let decodedMessage = null;
      try {
        decodedMessage = codecs.AgentClientMessage.fromBinary(Buffer.from(frame.data_base64, "base64"));
      } catch {
        // Preserve the normal decode error at the forwarding boundary.
      }
      if (owner.isSettledTurn(frame.turn_id)) {
        const action = cancelSubagentAction(decodedMessage);
        if (action) {
          const target = action.value.subagentId;
          await owner.interruptSessionTree?.(target, {
            code: "user",
            message: "subagent tree cancelled after parent settlement",
          });
        }
        return;
      }
      const turn = owner.getActiveTurnForMessage(frame);
      const message = decodedMessage || codecs.AgentClientMessage.fromBinary(Buffer.from(frame.data_base64, "base64"));
      if (!message.message) throw protocolError("protocol-error", "empty AgentClientMessage");
      const action = cancelSubagentAction(message);
      if (action) {
        const target = action.value.subagentId;
        await owner.interruptSessionTree?.(target, {
          code: "user",
          message: "subagent tree cancelled",
        });
      }
      if (message.message.case === "conversationAction") {
        turn.receipts?.prepare(message.message.value.action);
        adaptConversationActionForLocalRun(turn, message.message.value.action);
        owner.observeConversationAction?.(turn.sessionId, turn.officialTurnId, message.message.value);
      }
      if (message.message.case === "runRequest") {
        logger("second runRequest on one stream ignored");
        return;
      }
      const exec = clientExecEvent(message);
      if (exec) {
        if (exec.terminal) turn.pendingExec.delete(exec.id);
        await owner.emitExecEvent(turn, "from_client", message.toBinary());
      }
      if (
        message.message.case === "conversationAction" &&
        message.message.value.action?.case === "cancelAction"
      ) {
        const reason = message.message.value.action.value.reason || "user";
        turn.clientCancelAction = true;
        owner.observeClientCancel(turn, reason);
        await owner.cancelTurnCascade(turn, reason);
      }
      const bytes = message.toBinary();
      await turn.requests.push(message, bytes.length);
    },

    async cancelRun(frame, io) {
      return owner.cancelRun(frame, io);
    },

    beginClose() {
      owner.beginClose();
    },

    async close(reason, options) {
      return owner.closeTurns(reason, options);
    },

    activeTurnSummary() {
      return owner.activeTurnSummary();
    },

    executeTurn,

    async deliverCancelAction(turn, reasonCode) {
      const cancel = new codecs.AgentClientMessage({
        message: {
          case: "conversationAction",
          value: {
            action: {
              case: "cancelAction",
              value: { reason: reasonCode },
            },
          },
        },
      });
      await api.pushClientMessage({
        request_id: turn.requestId,
        session_id: turn.sessionId,
        turn_id: turn.turnId,
        data_base64: Buffer.from(cancel.toBinary()).toString("base64"),
      }, turn.io);
    },
  };

  return Object.freeze(api);
}

module.exports = Object.freeze({ createRunService });
