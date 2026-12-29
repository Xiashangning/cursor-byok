// Tool/resources adapter tests: the exact web tool wire bytes, Exec
// frames, per-turn resource leases, and stale client-message handling.
import test from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const runtime = require("../../generated/runtime.cjs");
const { createRunService } = require("../run.cjs");
const { createTransportApplication } = require("../transport.cjs");
const { createAgentToolsClient } = require("../agent_tools.cjs");
const { createTurnOwner } = require("../turn.cjs");
const protocol = require("../protocol.cjs");

const LIFECYCLE = "11111111-1111-4111-8111-111111111111";

function codeOf(error) {
  return error && error.code;
}

function varint(value) {
  const bytes = [];
  while (value > 0x7f) {
    bytes.push((value & 0x7f) | 0x80);
    value = Math.floor(value / 128);
  }
  bytes.push(value);
  return Buffer.from(bytes);
}

function field(number, payload) {
  return Buffer.concat([varint(number * 8 + 2), varint(payload.length), Buffer.from(payload)]);
}

function stringField(number, value) {
  return field(number, Buffer.from(value, "utf8"));
}

function searchResponse(answer, documents) {
  const parts = [];
  if (answer !== undefined) parts.push(stringField(1, answer));
  for (const document of documents) {
    parts.push(
      field(
        2,
        Buffer.concat([
          stringField(1, document.url || ""),
          stringField(2, document.title || ""),
          stringField(3, document.text || ""),
        ]),
      ),
    );
  }
  return Buffer.concat(parts);
}

function fetchSuccess(content) {
  return field(1, stringField(1, content));
}

function fetchError(message, isTimeout) {
  return field(2, Buffer.concat([stringField(1, message), Buffer.from([0x10, isTimeout ? 1 : 0])]));
}

function varintField(number, value) {
  return Buffer.concat([varint(number * 8), varint(value)]);
}

function imageSuccess(imageData, mimeType) {
  return field(1, Buffer.concat([stringField(1, imageData), stringField(2, mimeType)]));
}

function imageError({ error, modelRestricted = false, providerStatusCode, contentSafetyBlocked = false }) {
  return field(2, Buffer.concat([
    stringField(1, error),
    varintField(2, modelRestricted ? 1 : 0),
    ...(providerStatusCode === undefined ? [] : [varintField(3, providerStatusCode)]),
    varintField(4, contentSafetyBlocked ? 1 : 0),
  ]));
}

function toolClient(responseFor) {
  const calls = [];
  const client = createAgentToolsClient({
    transport: {
      request: async (type, fields, options) => {
        calls.push({ type, fields, options });
        return responseFor(fields.tool);
      },
    },
  });
  return { client, calls };
}

test("web search decodes the 3.27 answer and document fields", async () => {
  const bytes = searchResponse("answer text", [
    { url: "https://example.com/a", title: "A", text: "first" },
    { url: "https://example.com/b", title: "B", text: "second" },
  ]);
  const { client, calls } = toolClient(() => ({
    data_base64: bytes.toString("base64"),
    error: null,
  }));
  const request = { toBinary: () => Buffer.from([0x0a, 0x01, 0x71]) };
  const result = await client.runWebSearch(request);
  assert.deepEqual(result, {
    answer: "answer text",
    documents: [
      { url: "https://example.com/a", title: "A", text: "first" },
      { url: "https://example.com/b", title: "B", text: "second" },
    ],
  });
  assert.equal(calls[0].fields.tool, "web_search");
  assert.equal(calls[0].fields.data_base64, request.toBinary().toString("base64"));
});

test("web search without an answer returns only documents", async () => {
  const { client } = toolClient(() => ({
    data_base64: searchResponse(undefined, [{ url: "u", title: "t", text: "x" }]).toString("base64"),
    error: null,
  }));
  assert.deepEqual(await client.runWebSearch({ toBinary: () => Buffer.from([0x0a, 0x01, 0x71]) }), {
    documents: [{ url: "u", title: "t", text: "x" }],
  });
});

test("web fetch decodes success and timeout errors", async () => {
  const success = toolClient(() => ({
    data_base64: fetchSuccess("full page").toString("base64"),
    error: null,
  }));
  assert.deepEqual(await success.client.runWebFetch({ toBinary: () => Buffer.from([0x0a, 0x01, 0x75]) }), {
    result: { case: "success", value: { content: "full page" } },
  });

  const failure = toolClient(() => ({
    data_base64: fetchError("request timed out", true).toString("base64"),
    error: null,
  }));
  assert.deepEqual(await failure.client.runWebFetch({ toBinary: () => Buffer.from([0x0a, 0x01, 0x75]) }), {
    result: { case: "error", value: { error: "request timed out", isTimeout: true } },
  });
});

test("a bridge error rejects the web tool call instead of fabricating a result", async () => {
  const { client } = toolClient(() => ({
    data_base64: null,
    error: { code: "protocol-error", message: "search failed", retry: "never" },
  }));
  await assert.rejects(
    client.runWebSearch({ toBinary: () => Buffer.from([0x0a, 0x01, 0x71]) }),
    (error) => codeOf(error) === "protocol-error",
  );
});

test("GenerateImage decodes the exact RPC success, error, and empty result", async () => {
  const request = { toBinary: () => Buffer.from([0x0a, 0x04, 0x64, 0x72, 0x61, 0x77]) };
  const success = toolClient(() => ({
    data_base64: imageSuccess("aGVhZA==", "image/png").toString("base64"),
    error: null,
  }));
  assert.deepEqual(await success.client.runGenerateImage(request), {
    result: { case: "success", value: { imageData: "aGVhZA==", mimeType: "image/png" } },
  });
  assert.equal(success.calls[0].fields.tool, "generate_image");
  assert.equal(success.calls[0].fields.data_base64, request.toBinary().toString("base64"));

  const failure = toolClient(() => ({
    data_base64: imageError({
      error: "provider rejected the image",
      modelRestricted: true,
      providerStatusCode: 400,
      contentSafetyBlocked: true,
    }).toString("base64"),
    error: null,
  }));
  assert.deepEqual(await failure.client.runGenerateImage(request), {
    result: {
      case: "error",
      value: {
        error: "provider rejected the image",
        modelRestricted: true,
        providerStatusCode: 400,
        contentSafetyBlocked: true,
      },
    },
  });

  const withoutStatus = toolClient(() => ({
    data_base64: imageError({ error: "restricted", modelRestricted: true }).toString("base64"),
    error: null,
  }));
  assert.deepEqual(await withoutStatus.client.runGenerateImage(request), {
    result: {
      case: "error",
      value: { error: "restricted", modelRestricted: true, contentSafetyBlocked: false },
    },
  });

  const empty = toolClient(() => ({ data_base64: "", error: null }));
  assert.deepEqual(await empty.client.runGenerateImage(request), { result: { case: undefined } });
});

test("fixed XSearch never sends a frame", async () => {
  const { client, calls } = toolClient(() => {
    throw new Error("transport must not be called");
  });
  await assert.rejects(client.runXSearch(), (error) => codeOf(error) === "unsupported-tool");
  assert.equal(calls.length, 0);
});

test("web tool cancellation is request-cancelled and carries the signal", async () => {
  const controller = new AbortController();
  const client = createAgentToolsClient({
    transport: {
      request: async (_type, _fields, options) => {
        assert.equal(options.signal, controller.signal);
        controller.abort();
        throw Object.assign(new Error("cancelled"), { code: "request-cancelled" });
      },
    },
  });
  await assert.rejects(
    client.runWebSearch({ toBinary: () => Buffer.from([0x0a, 0x01, 0x71]) }, { signal: controller.signal }),
    (error) => codeOf(error) === "request-cancelled",
  );
  const already = new AbortController();
  already.abort();
  await assert.rejects(
    client.runWebFetch({ toBinary: () => Buffer.from([0x0a, 0x01, 0x75]) }, { signal: already.signal }),
    (error) => codeOf(error) === "request-cancelled",
  );
});

function runMessage() {
  return new runtime.AgentClientMessage({
    message: {
      case: "runRequest",
      value: new runtime.AgentRunRequest({
        conversationState: new runtime.ConversationStateStructure(),
        action: new runtime.ConversationAction({}),
      }),
    },
  });
}

function richRunMessage() {
  return new runtime.AgentClientMessage({
    message: {
      case: "runRequest",
      value: new runtime.AgentRunRequest({
        conversationId: "conversation-matrix",
        conversationState: new runtime.ConversationStateStructure({
          rootPromptMessagesJson: [Buffer.from(JSON.stringify({ role: "user", content: "run" }))],
        }),
        action: new runtime.ConversationAction({
          action: { case: "userMessageAction", value: { text: "run" } },
        }),
        modelDetails: new runtime.ModelDetails({ modelId: "byok-model" }),
        requestedModel: new runtime.RequestedModel({ modelId: "byok-model" }),
      }),
    },
  });
}

function runFrame(turnId, sessionId = "session-1") {
  return {
    lifecycle_id: LIFECYCLE,
    correlation_id: 1,
    request_id: `request-${turnId}`,
    session_id: sessionId,
    turn_id: turnId,
    data_base64: Buffer.from(runMessage().toBinary()).toString("base64"),
  };
}

function clientFrame(turnId, message, sessionId = "session-1") {
  return {
    lifecycle_id: LIFECYCLE,
    request_id: `request-${turnId}`,
    session_id: sessionId,
    turn_id: turnId,
    data_base64: Buffer.from(message.toBinary()).toString("base64"),
  };
}

const EXEC_SERVER_CASES = [
  "shellArgs",
  "writeArgs",
  "deleteArgs",
  "grepArgs",
  "readArgs",
  "redactedReadArgs",
  "lsArgs",
  "diagnosticsArgs",
  "requestContextArgs",
  "mcpArgs",
  "shellStreamArgs",
  "backgroundShellSpawnArgs",
  "listMcpResourcesExecArgs",
  "readMcpResourceExecArgs",
  "mcpStateExecArgs",
  "fetchArgs",
  "recordScreenArgs",
  "computerUseArgs",
  "writeShellStdinArgs",
  "executeHookArgs",
  "subagentArgs",
  "forceBackgroundShellArgs",
  "forceBackgroundSubagentArgs",
  "subagentAwaitArgs",
  "smartModeClassifierArgs",
  "canvasDiagnosticsArgs",
  "shellAllowlistPrecheckArgs",
  "mcpAllowlistPrecheckArgs",
  "webFetchAllowlistPrecheckArgs",
  "gitDiffRequest",
  "piReadArgs",
  "piBashArgs",
  "piEditArgs",
  "piWriteArgs",
  "piGrepArgs",
  "piFindArgs",
  "piLsArgs",
  "miniSweAgentBashArgs",
  "conversationSearchArgs",
  "agentStoreConflictArgs",
];

const EXEC_CLIENT_CASES = [
  "shellResult",
  "writeResult",
  "deleteResult",
  "grepResult",
  "readResult",
  "redactedReadResult",
  "lsResult",
  "diagnosticsResult",
  "requestContextResult",
  "mcpResult",
  "shellStream",
  "backgroundShellSpawnResult",
  "listMcpResourcesExecResult",
  "readMcpResourceExecResult",
  "mcpStateExecResult",
  "fetchResult",
  "recordScreenResult",
  "computerUseResult",
  "writeShellStdinResult",
  "executeHookResult",
  "subagentResult",
  "forceBackgroundShellResult",
  "forceBackgroundSubagentResult",
  "subagentAwaitResult",
  "smartModeClassifierResult",
  "canvasDiagnosticsResult",
  "shellAllowlistPrecheckResult",
  "mcpAllowlistPrecheckResult",
  "webFetchAllowlistPrecheckResult",
  "gitDiffResponse",
  "piReadResult",
  "piBashResult",
  "piEditResult",
  "piWriteResult",
  "piGrepResult",
  "piFindResult",
  "piLsResult",
  "conversationSearchResult",
  "agentStoreConflictResult",
  "miniSweAgentBashResult",
];

function execServerMessage(caseName) {
  return new runtime.AgentServerMessage({
    message: {
      case: "execServerMessage",
      value: new runtime.ExecServerMessage({
        id: 100,
        execId: `server-${caseName}`,
        message: { case: caseName, value: {} },
      }),
    },
  });
}

function shellToolInteraction(caseName, callId = "call-shell") {
  const tool = {
    tool: {
      case: "shellToolCall",
      value: {
        args: { command: "printf ok", toolCallId: callId, skipApproval: false },
      },
    },
  };
  if (caseName === "toolCallCompleted") {
    tool.tool.value.result = {
      result: {
        case: "success",
        value: { command: "printf ok", workingDirectory: "", exitCode: 0, stdout: "ok", stderr: "" },
      },
    };
  }
  return new runtime.AgentServerMessage({
    message: {
      case: "interactionUpdate",
      value: {
        message: {
          case: caseName,
          value: { callId, modelCallId: "model-call", toolCall: tool },
        },
      },
    },
  });
}

function shellExecMessage(id, callId = "call-shell") {
  return new runtime.AgentServerMessage({
    message: {
      case: "execServerMessage",
      value: new runtime.ExecServerMessage({
        id,
        execId: "exec-shell",
        message: {
          case: "shellStreamArgs",
          value: { command: "printf ok", toolCallId: callId, skipApproval: false },
        },
      }),
    },
  });
}

function checkpointMessage() {
  return new runtime.AgentServerMessage({
    message: {
      case: "conversationCheckpointUpdate",
      value: new runtime.ConversationStateStructure(),
    },
  });
}

function turnEndedMessage() {
  return new runtime.AgentServerMessage({
    message: {
      case: "interactionUpdate",
      value: { message: { case: "turnEnded", value: {} } },
    },
  });
}

function thinkingMessage(caseName, value) {
  return new runtime.AgentServerMessage({
    message: {
      case: "interactionUpdate",
      value: { message: { case: caseName, value } },
    },
  });
}

function execClientMessage(caseName) {
  return new runtime.AgentClientMessage({
    message: {
      case: "execClientMessage",
      value: new runtime.ExecClientMessage({
        id: 100,
        execId: `client-${caseName}`,
        message: { case: caseName, value: {} },
      }),
    },
  });
}

function readResult(id) {
  return new runtime.AgentClientMessage({
    message: {
      case: "execClientMessage",
      value: new runtime.ExecClientMessage({
        id,
        message: {
          case: "readResult",
          value: {
            result: {
              case: "success",
              value: { path: "/tmp/x", content: "hello", totalLines: 1, fileSize: 5 },
            },
          },
        },
      }),
    },
  });
}

function fakeHost() {
  const leases = [];
  const turns = new Map();
  const execListeners = new Set();
  const host = {
    async openSession({ prepare, context }) {
      return {
        lifecycleId: context.lifecycleId,
        sessionId: prepare.sessionId,
        store: {
          getConversationState() {
            return { toBinary: () => prepare.initialHistory };
          },
        },
      };
    },
    async closeSession() {},
    runTurn({ session, context, requestId, turnId, events }) {
      const record = {
        session,
        context,
        requestId,
        turnId,
        events,
        lease: null,
        drainResult: null,
        settlement: null,
      };
      turns.set(session.sessionId, record);
      return {
        events,
        settled: Promise.resolve(),
        setLease(lease) {
          record.lease = lease;
        },
        setDrainResult(result) {
          record.drainResult = result;
        },
        settle(settlement) {
          record.settlement = settlement;
        },
      };
    },
    subscribeExecEvents(listener) {
      const subscription = {
        closed: false,
        async close() {
          subscription.closed = true;
          execListeners.delete(listener);
        },
      };
      execListeners.add(listener);
      return subscription;
    },
    async publishExecEvent(event) {
      for (const listener of execListeners) await listener(event);
    },
    async acquireTurnLease(input) {
      const lease = {
        resources: input.accessor,
        cancelled: null,
        released: false,
        async cancel(reason) {
          this.cancelled = reason;
        },
        async drain() {
          return { status: "drained", pendingExecIds: [] };
        },
        async release() {
          this.released = true;
        },
      };
      leases.push({ input, lease });
      return lease;
    },
  };
  return { host, leases, turns };
}

function runAgent(services, resources) {
  return services.agentClient.run(
    runtime.createContext(),
    new runtime.ConversationStateStructure(),
    new runtime.ConversationAction({}),
    new runtime.ModelDetails(),
    null,
    resources,
    new runtime.InMemoryBlobStore(),
    new runtime.ControlledConversationActionManager(),
    { async handleCheckpoint() {} },
    [],
    {},
  );
}

function sessionRunService({ serveRun, host, runner, completionItems }) {
  return createRunService({
    serveRun,
    createContext: runtime.createContext,
    codecs: {
      AgentClientMessage: runtime.AgentClientMessage,
      AgentServerMessage: runtime.AgentServerMessage,
    },
    host,
    runnerFor: () => runner,
    completionItems,
  });
}

// Only the runner/client are scripted; cancellation, routing and Exec framing
// exercise createRunService. This fixture is not native Cursor evidence.
async function independentRunTree(t) {
  const nodes = new Map([
    ["parent", null], ["child-a", "parent"], ["child-b", "parent"],
    ["grandchild", "child-a"], ["great-grandchild", "grandchild"],
  ].map(([id, parent]) => [id, {
    id, parent, ready: Promise.withResolvers(), inference: Promise.withResolvers(),
    toolSent: Promise.withResolvers(), toolReceived: Promise.withResolvers(),
    finish: Promise.withResolvers(), frames: [], received: [], signal: null,
  }]));
  const service = sessionRunService({
    host: fakeHost().host,
    runner: { run: async () => {} },
    serveRun: async function* (_services, requests, context) {
      const iterator = requests[Symbol.asyncIterator]();
      const first = await iterator.next();
      const node = nodes.get(first.value.message.value.conversationId);
      node.signal = context.signal;
      const aborted = Promise.withResolvers();
      const abort = () => aborted.resolve();
      context.signal.addEventListener("abort", abort, { once: true });
      node.ready.resolve();
      try {
        await Promise.race([node.inference.promise, aborted.promise]);
        if (context.signal.aborted) return;
        yield execServerRead(7);
        for await (const message of iterator) {
          node.received.push(message);
          if (message.message.case === "execClientMessage") {
            node.toolReceived.resolve(message);
            await Promise.race([node.finish.promise, aborted.promise]);
            return;
          }
          if (message.message.value?.action?.case === "cancelAction") return;
        }
      } finally {
        context.signal.removeEventListener("abort", abort);
      }
    },
  });
  t.after(() => service.close());
  for (const node of nodes.values()) {
    node.io = { send: async (type, fields) => {
      node.frames.push({ type, fields });
      if (type === "server_message") node.toolSent.resolve();
    } };
    const message = runMessage();
    message.message.value.conversationId = node.id;
    node.handle = await service.startTurn({
      ...runFrame(node.id, node.id),
      data_base64: Buffer.from(message.toBinary()).toString("base64"),
      conversation_identity: node.parent ? {
        subagent_kind: "generalPurpose", parent_conversation_id: node.parent,
        parent_tool_call_id: `call-${node.id}`,
      } : undefined,
    }, node.io);
    await Promise.race([node.ready.promise, node.handle.settled.then((result) => {
      throw new Error(`Run ${node.id} settled before ready: ${JSON.stringify(result)}`);
    })]);
  }
  return { service, nodes };
}

test("independent Run baseline: parent cancellation leaves sibling and descendant tool channels alive", { timeout: 5000 }, async (t) => {
  const { service, nodes } = await independentRunTree(t);
  const parent = nodes.get("parent");
  await service.cancelRun({ correlation_id: 11, request_id: "request-parent", turn_id: "parent", reason: { code: "user" } }, parent.io);
  assert.equal((await parent.handle.settled).outcome, "cancelled");
  for (const node of [...nodes.values()].slice(1)) {
    assert.equal(node.signal.aborted, false, node.id);
    node.inference.resolve();
    await node.toolSent.promise;
    await service.pushClientMessage(clientFrame(node.id, readResult(7), node.id), node.io);
    const result = await node.toolReceived.promise;
    assert.deepEqual(Buffer.from(result.toBinary()), Buffer.from(readResult(7).toBinary()));
    assert.deepEqual(node.frames.filter((f) => f.type === "exec_event").map((f) => f.fields.direction), ["to_client", "from_client"]);
    assert.ok(node.frames.every((f) => f.fields.request_id === `request-${node.id}`));
  }
  const child = nodes.get("child-a");
  await service.cancelRun({ correlation_id: 12, request_id: "request-child-a", turn_id: "child-a", reason: { code: "user" } }, child.io);
  assert.equal((await child.handle.settled).outcome, "cancelled");
  // Descendant subtree cancellation belongs to the later host integration.
  for (const id of ["child-b", "grandchild", "great-grandchild"]) {
    const node = nodes.get(id);
    node.finish.resolve();
    assert.equal((await node.handle.settled).outcome, "completed", id);
  }
  for (const node of nodes.values()) {
    assert.equal(node.frames.filter((f) => f.type === "turn_end").length, 1, node.id);
  }
});

test("independent Run baseline: settled parent still routes CancelSubagent IDs to the tree", { timeout: 5000 }, async () => {
  const cases = ["child-a", "call-child-a"].map((subagentId) => new runtime.AgentClientMessage({
    message: { case: "conversationAction", value: new runtime.ConversationAction({
      action: { case: "cancelSubagentAction", value: { subagentId } },
    }) },
  }));
  const { received } = await forwardClientCases(cases);
  assert.deepEqual(received.map((m) => m.message.value.action.value.subagentId), ["child-a", "call-child-a"]);
  let delivered = 0;
  const interruptions = [];
  const fixture = fakeHost();
  fixture.host.interruptSessionTree = async (target, reason) => {
    interruptions.push({ target, reason });
  };
  const service = sessionRunService({
    host: fixture.host, runner: { run: async () => {} },
    serveRun: async function* (_services, requests) {
      for await (const _message of requests) { delivered += 1; return; }
    },
  });
  const io = { send: async () => {} };
  const parent = await service.startTurn(runFrame("settled-parent"), io);
  await parent.settled;
  for (const message of cases) await service.pushClientMessage(clientFrame("settled-parent", message), io);
  assert.equal(delivered, 1, "late child controls do not reopen the settled parent stream");
  assert.deepEqual(interruptions.map(({ target }) => target), ["child-a", "call-child-a"]);
  assert.ok(interruptions.every(({ reason }) => reason.message.includes("after parent settlement")));
  await service.close();
});

test("independent child checkpoints are not projected into parent history", async () => {
  const checkpoints = [];
  const serveRun = async function* (services) {
    await services.agentClient.run(
      runtime.createContext(),
      new runtime.ConversationStateStructure(),
      new runtime.ConversationAction({}),
      new runtime.ModelDetails(),
      null,
      { get: () => "resources" },
      new runtime.InMemoryBlobStore(),
      new runtime.ControlledConversationActionManager(),
      {
        async handleCheckpoint(_ctx, checkpoint) {
          checkpoints.push(checkpoint.clone());
        },
        getLatestCheckpoint() {
          return checkpoints.at(-1);
        },
      },
      [],
      {},
    );
  };
  const parent = sessionRunService({
    serveRun,
    host: fakeHost().host,
    runner: {
      run: async ({ checkpointHandler, conversationState }) => {
        await checkpointHandler.handleCheckpoint(runtime.createContext(), conversationState);
      },
    },
  });
  const handle = await parent.startTurn(runFrame("parent", "parent-session"), {
    send: async () => {},
  });
  await handle.settled;
  assert.deepEqual(checkpoints.at(-1).subagentRunsByParentToolCallId, {});
});

test("client-side subagent messages preserve their identity independently of the transport turn", async () => {
  let observed = null;
  const serveRun = async function* (_services, requests) {
    for await (const message of requests) {
      observed = message;
      break;
    }
  };
  const service = sessionRunService({
    serveRun,
    host: fakeHost().host,
    runner: { run: async () => {} },
  });
  const message = runMessage();
  message.message.value.action = new runtime.ConversationAction({
    action: {
      case: "userMessageAction",
      value: { userMessage: { text: "continue the child task", messageId: "" } },
    },
  });
  const handle = await service.startTurn(
    {
      ...runFrame("child-turn", "child-session"),
      data_base64: Buffer.from(message.toBinary()).toString("base64"),
      conversation_identity: {
        subagent_kind: "generalPurpose",
        parent_conversation_id: "parent-session",
        parent_tool_call_id: "call-child",
      },
    },
    { send: async () => {} },
  );
  await handle.settled;
  const action = observed.message.value.action.action;
  assert.equal(action.case, "userMessageAction");
  assert.equal(action.value.userMessage.messageId, "");
  assert.deepEqual(observed.toBinary(), message.toBinary());
});

test("cancelAction cascades background work only for a child Run", async () => {
  const { host } = fakeHost();
  const cancellations = [];
  host.cancelBackgroundWork = async (sessionId) => {
    cancellations.push(sessionId);
  };
  const action = new runtime.AgentClientMessage({
    message: {
      case: "conversationAction",
      value: new runtime.ConversationAction({
        action: { case: "cancelAction", value: { reason: "user" } },
      }),
    },
  });
  await forwardClientCases([action], {
    host,
    frame: {
      ...runFrame("child-cancel", "child-session"),
      conversation_identity: {
        subagent_kind: "general_purpose",
        parent_conversation_id: "root-session",
        parent_tool_call_id: "call-child",
        root_conversation_id: "root-session",
      },
    },
  });
  assert.deepEqual(cancellations, ["child-session"]);

  await forwardClientCases([action], { host, frame: runFrame("root-cancel", "root-session") });
  assert.deepEqual(cancellations, ["child-session"], "main-agent cancelAction must leave background work running");
});

test("last client disconnect cleans up the detached turn, not its subtree", async () => {
  const { host } = fakeHost();
  const cancelled = [];
  host.cancelTurnShells = async (...scope) => cancelled.push(scope);
  host.cancelBackgroundWork = async () => assert.fail("disconnect must not sweep descendants");
  const service = sessionRunService({
    serveRun: async function* (_services, requests) {
      for await (const _request of requests) { /* wait for the client to close */ }
    },
    host,
    runner: { run: async () => {} },
  });
  const io = { send: async () => {} };
  const handle = await service.startTurn(runFrame("detached", "root-session"), io);
  await service.cancelRun({ correlation_id: 13, request_id: "request-detached", turn_id: "detached", reason: { code: "client-disconnected" } }, io);
  const settlement = await handle.settled;
  assert.equal(settlement.outcome, "cancelled");
  assert.equal(settlement.error.code, "client-disconnected");
  assert.deepEqual(cancelled, [["root-session", "detached"]]);
});

test("a continuation cancels and settles the previous session turn before admission", async () => {
  const service = sessionRunService({
    serveRun: async function* (_services, _requests, context) {
      await new Promise((resolve) => context.signal.addEventListener("abort", resolve, { once: true }));
    },
    host: fakeHost().host,
    runner: { run: async () => {} },
  });
  const io = { send: async () => {} };
  const first = await service.startTurn(runFrame("before-continuation"), io);
  const second = await service.startTurn(runFrame("after-continuation"), io);
  assert.equal((await first.settled).outcome, "cancelled");
  assert.equal(second.turnId, "after-continuation");
  await service.cancelRun({ correlation_id: 14, request_id: "request-after-continuation", turn_id: "after-continuation", reason: { code: "user" } }, io);
  assert.equal((await second.settled).outcome, "cancelled");
  await service.close();
});

test("run service rejects a first message that is not a runRequest", async () => {
  const service = sessionRunService({
    serveRun: async function* () {},
    host: fakeHost().host,
    runner: { run: async () => {} },
  });
  const sent = [];
  const heartbeat = new runtime.AgentClientMessage({
    message: { case: "clientHeartbeat", value: {} },
  });
  const frame = { ...runFrame("turn-1"), data_base64: Buffer.from(heartbeat.toBinary()).toString("base64") };
  const admission = await service.startTurn(frame, {
    send: async (type, fields) => {
      protocol.validateFrame({ protocol_version: 2, type, lifecycle_id: LIFECYCLE, ...fields }, { direction: "N2R" });
      sent.push({ type, fields });
    },
  });
  assert.equal(admission.admitted, false);
  assert.equal(sent.length, 1);
  assert.equal(sent[0].type, "turn_admission");
  assert.equal(sent[0].fields.response_to, 1);
  assert.equal(sent[0].fields.status, "rejected");
  assert.equal(sent[0].fields.error.code, "protocol-error");
});

test("outer ConnectError preserves structured details through the turn_end frame", async () => {
  const frames = [];
  const service = sessionRunService({
    serveRun: async function* () {
      const error = new runtime.ConnectError("upstream unavailable", runtime.Code.Unavailable);
      error.details.push({ type: "test.RetryInfo", value: new Uint8Array([8, 2]) });
      throw error;
    },
    host: fakeHost().host,
    runner: { run: async () => {} },
  });
  const handle = await service.startTurn(runFrame("connect-error"), {
    send: async (type, fields) => frames.push({ type, ...fields }),
  });
  const settlement = await handle.settled;
  assert.equal(settlement.outcome, "error");
  assert.deepEqual(settlement.error, {
    code: "unavailable",
    message: "[unavailable] upstream unavailable",
    retry: "new-request",
    details: [{ type: "test.RetryInfo", value: "CAI=" }],
  });
  assert.deepEqual(frames.find(frame => frame.type === "turn_end").error, settlement.error);
  await service.close();
});

test("run service ignores a second runRequest inside a turn", async () => {
  const service = sessionRunService({
    serveRun: async function* (_services, requests, context) {
      for await (const _message of requests) {
        if (context.signal.aborted) return;
      }
    },
    host: fakeHost().host,
    runner: { run: async () => {} },
  });
  const io = { send: async () => {} };
  const handle = await service.startTurn(runFrame("turn-1"), io);
  await assert.doesNotReject(
    service.pushClientMessage(
      { ...runFrame("turn-1"), request_id: "request-turn-1" },
      io,
    ),
  );
  await service.close();
  await handle.settled;
});

test("run service drops late client messages after settlement", async () => {
  let delivered = 0;
  const service = sessionRunService({
    serveRun: async function* (_services, requests) {
      for await (const _message of requests) {
        delivered += 1;
        return;
      }
    },
    host: fakeHost().host,
    runner: { run: async () => {} },
  });
  const io = { send: async () => {} };
  const handle = await service.startTurn(runFrame("turn-1"), io);
  await handle.settled;
  const late = new runtime.AgentClientMessage({
    message: { case: "clientHeartbeat", value: {} },
  });
  await assert.doesNotReject(() => service.pushClientMessage(clientFrame("turn-1", late), io));
  assert.equal(delivered, 1, "late client messages do not reopen the settled run stream");
  await service.close();
});

test("run service emits raw exec frames in both directions", async () => {
  const sent = [];
  const service = sessionRunService({
    serveRun: async function* (_services, requests) {
      yield new runtime.AgentServerMessage({
        message: {
          case: "execServerMessage",
          value: new runtime.ExecServerMessage({
            id: 7,
            message: { case: "readArgs", value: { path: "/tmp/x" } },
          }),
        },
      });
      for await (const message of requests) {
        if (message.message?.case === "execClientMessage") return;
      }
    },
    host: fakeHost().host,
    runner: { run: async () => {} },
  });
  const io = {
    send: async (type, fields) => sent.push({ type, fields }),
  };
  const handle = await service.startTurn(runFrame("turn-1"), io);
  await new Promise((resolve) => setTimeout(resolve, 20));
  await service.pushClientMessage(clientFrame("turn-1", readResult(7)), io);
  await handle.settled;
  const execFrames = sent.filter((frame) => frame.type === "exec_event");
  assert.equal(execFrames.length, 2);
  assert.equal(execFrames[0].fields.direction, "to_client");
  assert.equal(execFrames[1].fields.direction, "from_client");
  const outward = runtime.AgentServerMessage.fromBinary(
    Buffer.from(execFrames[0].fields.data_base64, "base64"),
  );
  assert.equal(outward.message.case, "execServerMessage");
  assert.equal(outward.message.value.id, 7);
  const inward = runtime.AgentClientMessage.fromBinary(
    Buffer.from(execFrames[1].fields.data_base64, "base64"),
  );
  assert.equal(inward.message.case, "execClientMessage");
  assert.equal(inward.message.value.id, 7);
  await service.close();
});

test("remote projection leaves Exec execution to Cursor and preserves daemon completion", async () => {
  const { host } = fakeHost();
  const sent = [];
  const service = sessionRunService({
    serveRun: async function* () {
      yield thinkingMessage("thinkingDelta", { text: "real thought", thinkingStyle: 1 });
      yield thinkingMessage("thinkingCompleted", { thinkingDurationMs: 12 });
      yield thinkingMessage("thinkingDelta", { text: "", thinkingStyle: 1 });
      yield thinkingMessage("thinkingCompleted", { thinkingDurationMs: 1 });
      yield shellToolInteraction("toolCallStarted");
      yield shellExecMessage(8);
      yield shellToolInteraction("toolCallCompleted");
      yield checkpointMessage();
      yield turnEndedMessage();
      yield checkpointMessage();
    },
    host,
    runner: { run: async () => {} },
  });
  const handle = await service.startTurn(runFrame("turn-shell-projection"), {
    send: async (type, fields) => sent.push({ type, fields }),
  });
  await handle.settled;
  const messages = sent
    .filter((entry) => entry.type === "server_message")
    .map((entry) => runtime.AgentServerMessage.fromBinary(Buffer.from(entry.fields.data_base64, "base64")));
  assert.deepEqual(
    messages.map((message) => `${message.message.case}:${message.message.value?.message?.case ?? ""}`),
    [
      "interactionUpdate:thinkingDelta",
      "interactionUpdate:thinkingCompleted",
      "interactionUpdate:toolCallStarted",
      "execServerMessage:shellStreamArgs",
      "interactionUpdate:toolCallCompleted",
      "conversationCheckpointUpdate:",
      "interactionUpdate:turnEnded",
      "conversationCheckpointUpdate:",
    ],
  );
  const exec = messages.find((message) => message.message.case === "execServerMessage").message.value.message.value;
  assert.equal(exec.skipApproval, false);
  await service.close();
});

test("manual summary delivers its checkpoint and closes without offering an in-stream follow-up", async () => {
  const { host } = fakeHost();
  const sent = [];
  const service = sessionRunService({
    serveRun: async function* () {
      yield thinkingMessage("summaryStarted", {});
      yield thinkingMessage("summaryCompleted", {});
      yield turnEndedMessage();
      yield checkpointMessage();
    },
    host,
    runner: { run: async () => {} },
  });
  const request = runMessage();
  request.message.value.action = new runtime.ConversationAction({
    action: { case: "summarizeAction", value: {} },
  });
  const frame = { ...runFrame("turn-summary"), data_base64: Buffer.from(request.toBinary()).toString("base64") };
  try {
    const turn = await service.startTurn(frame, { send: async (type, fields) => sent.push({ type, fields }) });
    await turn.settled;
    assert.deepEqual(sent.map(({ type, fields }) => {
      if (type !== "server_message") return type;
      const { message } = runtime.AgentServerMessage.fromBinary(Buffer.from(fields.data_base64, "base64"));
      return message.value.message?.case ?? message.case;
    }), ["turn_admission", "summaryStarted", "summaryCompleted", "conversationCheckpointUpdate", "turn_end"]);
    assert.equal(sent[0].fields.status, "accepted");
    assert.equal(sent.at(-1).fields.outcome, "completed");
  } finally {
    await service.close();
  }
});

test("HostTurn events carry multiple raw server messages and one ordered terminal", async () => {
  const { host } = fakeHost();
  const observed = [];
  const runTurn = host.runTurn;
  host.runTurn = (input) => {
    const turn = runTurn(input);
    return {
      ...turn,
      events: (async function* () {
        for await (const event of turn.events) {
          observed.push(event);
          yield event;
        }
      })(),
    };
  };
  const messages = ["first", "second"].map(
    (text) =>
      new runtime.AgentServerMessage({
        message: {
          case: "interactionUpdate",
          value: new runtime.InteractionUpdate({
            message: { case: "tokenDelta", value: { text } },
          }),
        },
      }),
  );
  const service = sessionRunService({
    serveRun: async function* () {
      yield messages[0];
      yield messages[1];
    },
    host,
    runner: { run: async () => {} },
  });
  const sent = [];
  const handle = await service.startTurn(runFrame("turn-host-events"), {
    send: async (type, fields) => sent.push({ type, fields }),
  });
  await handle.settled;
  assert.deepEqual(observed.map((event) => event.type), [
    "server_message",
    "server_message",
    "turn_end",
  ]);
  assert.deepEqual(observed.map((event) => event.eventId), ["1", "2", "3"]);
  for (let index = 0; index < messages.length; index += 1) {
    assert.deepEqual(observed[index].data, Buffer.from(messages[index].toBinary()));
  }
  assert.deepEqual(sent.map((frame) => frame.type), [
    "turn_admission",
    "server_message",
    "server_message",
    "turn_end",
  ]);
  assert.equal(sent[0].fields.status, "accepted");
  assert.equal(observed.at(-1).settlement.outcome, "completed");
  await service.close();
});

test("HostTurn events close after cancellation with exactly one terminal", async () => {
  const { host } = fakeHost();
  const service = sessionRunService({
    serveRun: async function* (_services, _requests, context) {
      yield new runtime.AgentServerMessage({
        message: {
          case: "interactionUpdate",
          value: new runtime.InteractionUpdate({
            message: { case: "tokenDelta", value: { text: "partial" } },
          }),
        },
      });
      await new Promise((resolve) => {
        if (context.signal.aborted) resolve();
        else context.signal.addEventListener("abort", resolve, { once: true });
      });
    },
    host,
    runner: { run: async () => {} },
  });
  const sent = [];
  const io = {
    send: async (type, fields) => {
      protocol.validateFrame({ protocol_version: 2, type, lifecycle_id: LIFECYCLE, ...fields }, { direction: "N2R" });
      sent.push({ type, fields });
    },
  };
  const handle = await service.startTurn(runFrame("turn-host-cancel"), io);
  await service.cancelRun(
    {
      correlation_id: 77,
      request_id: "request-turn-host-cancel",
      turn_id: "turn-host-cancel",
      reason: { code: "user", message: "cancel" },
    },
    io,
  );
  await handle.settled;
  assert.equal(sent[0].type, "turn_admission");
  assert.equal(sent[0].fields.response_to, 1);
  assert.equal(sent[0].fields.status, "accepted");
  assert.ok(sent.some((frame) => frame.type === "server_message"));
  assert.ok(sent.some((frame) => frame.type === "turn_cancel_ack" && frame.fields.status === "accepted" && frame.fields.response_to === 77));
  assert.equal(sent.at(-1).type, "turn_end");
  assert.equal(sent.at(-1).fields.outcome, "cancelled");

  const closing = await service.startTurn(runFrame("turn-host-close"), io);
  await service.close();
  await closing.settled;
  const terminals = sent.filter((frame) => frame.type === "turn_end");
  assert.equal(terminals.length, 2);
  assert.equal(terminals[0].fields.turn_id, "turn-host-cancel");
  assert.equal(terminals[1].fields.turn_id, "turn-host-close");
  assert.equal(terminals[1].fields.outcome, "cancelled");
});

test("run service acquires and releases one lease per turn", async () => {
  const { host, leases } = fakeHost();
  const service = sessionRunService({
    serveRun: async function* (services) {
      await runAgent(services, { get: () => "resources" });
    },
    host,
    runner: {
      run: async (args) => {
        assert.equal(args.resources.get(), "resources");
        await new Promise((resolve) => setTimeout(resolve, 5));
      },
    },
  });
  const io = { send: async () => {} };
  const first = await service.startTurn(runFrame("turn-1"), io);
  await first.settled;
  assert.equal(leases.length, 1);
  assert.equal(leases[0].lease.released, true);
  await service.close();
});

test("host binds one accessor per turn and never captures the first one", async () => {
  const sessions = {
    createHostedSession: async () => {
      throw new Error("not used");
    },
    runTurn: async () => {
      throw new Error("not used");
    },
    cancelTurn: async () => {
      throw new Error("not used");
    },
    closeSession: async () => {},
    subscribeExecEvents: async () => ({ closed: false, close: async () => {} }),
  };
  const storage = {
    prepareSession: async () => {
      throw new Error("not used");
    },
    consumePreparedSessionStore: async () => {
      throw new Error("not used");
    },
    exportLatestCheckpoint: async () => {
      throw new Error("not used");
    },
    closeSession: async () => {},
  };
  const host = createTurnOwner({
    lifecycleId: LIFECYCLE,
    sessions,
    storage,
    resourceDrainTimeoutMs: 40,
  });
  let pending = ["2", "1", "2"];
  const session = { lifecycleId: LIFECYCLE, sessionId: "session-1" };
  const firstAccessor = { get: () => "first" };
  const first = await host.acquireTurnLease({
    session,
    requestId: "request-1",
    turnId: "turn-1",
    accessor: firstAccessor,
    pendingExecIds: () => pending,
  });
  assert.equal(first.resources, firstAccessor);
  assert.deepEqual(await first.drain(), { status: "timeout", pendingExecIds: ["1", "2"] });
  pending = [];
  assert.deepEqual(await first.drain(), { status: "drained", pendingExecIds: [] });
  await assert.rejects(
    host.acquireTurnLease({
      session,
      requestId: "request-2",
      turnId: "turn-2",
      accessor: { get: () => "second" },
      pendingExecIds: () => [],
    }),
    (error) => codeOf(error) === "protocol-error",
  );
  await first.release();
  await first.release();
  const secondAccessor = { get: () => "second" };
  const second = await host.acquireTurnLease({
    session,
    requestId: "request-2",
    turnId: "turn-2",
    accessor: secondAccessor,
    pendingExecIds: () => [],
  });
  assert.equal(second.resources, secondAccessor);
  assert.notEqual(second.resources, firstAccessor);
  await second.release();
});

test("host keeps concurrent session leases independent", async () => {
  const host = createTurnOwner({
    lifecycleId: LIFECYCLE,
    sessions: {
      createHostedSession: async () => {
        throw new Error("not used");
      },
      runTurn: async () => {
        throw new Error("not used");
      },
      cancelTurn: async () => {
        throw new Error("not used");
      },
      closeSession: async () => {},
      subscribeExecEvents: async () => ({ closed: false, close: async () => {} }),
    },
    storage: {
      prepareSession: async () => {
        throw new Error("not used");
      },
      consumePreparedSessionStore: async () => {
        throw new Error("not used");
      },
      exportLatestCheckpoint: async () => {
        throw new Error("not used");
      },
      closeSession: async () => {},
    },
    barrier: { checkpointBarrier: async () => ({}) },
    switches: { finishModelSwitch: async () => ({}) },
  });
  const a = await host.acquireTurnLease({
    session: { lifecycleId: LIFECYCLE, sessionId: "session-a" },
    requestId: "request-a",
    turnId: "turn-a",
    accessor: { get: () => "a" },
    pendingExecIds: () => [],
  });
  const b = await host.acquireTurnLease({
    session: { lifecycleId: LIFECYCLE, sessionId: "session-b" },
    requestId: "request-b",
    turnId: "turn-b",
    accessor: { get: () => "b" },
    pendingExecIds: () => [],
  });
  await a.release();
  assert.equal(b.resources.get(), "b");
  assert.deepEqual(await b.drain(), { status: "drained", pendingExecIds: [] });
  await b.release();
});
function clientControl(kind, id, extra = {}) {
  return new runtime.AgentClientMessage({
    message: {
      case: "execClientControlMessage",
      value: new runtime.ExecClientControlMessage({
        message: { case: kind, value: { id, ...extra } },
      }),
    },
  });
}

function serverAbort(id) {
  return new runtime.AgentServerMessage({
    message: {
      case: "execServerControlMessage",
      value: new runtime.ExecServerControlMessage({
        message: { case: "abort", value: { id } },
      }),
    },
  });
}

function execServerRead(id) {
  return new runtime.AgentServerMessage({
    message: {
      case: "execServerMessage",
      value: new runtime.ExecServerMessage({
        id,
        message: { case: "readArgs", value: { path: "/tmp/x" } },
      }),
    },
  });
}

test("run service publishes every ExecClientControlMessage and clears terminal ids", async () => {
  for (const kind of ["streamClose", "throw", "heartbeat", "readResult"]) {
    const { host, leases } = fakeHost();
    const service = sessionRunService({
      serveRun: async function* (services, requests) {
        await runAgent(services, { get: () => "resources" });
        yield execServerRead(7);
        for await (const message of requests) {
          if (message.message?.case === "runRequest") continue;
          const payload = message.message?.value?.message;
          if (kind === "heartbeat" && payload?.case === "heartbeat") continue;
          return;
        }
      },
      host,
      runner: { run: async () => {} },
    });
    const sent = [];
    const io = { send: async (type, fields) => sent.push({ type, fields }) };
    const handle = await service.startTurn(runFrame(`turn-${kind}`), io);
    await new Promise((resolve) => setTimeout(resolve, 10));
    const inputs = [];
    if (kind === "readResult") {
      const message = readResult(7);
      inputs.push(message);
      await service.pushClientMessage(clientFrame(`turn-${kind}`, message), io);
    } else {
      const control = clientControl(kind, 7, kind === "throw" ? { error: "boom" } : {});
      inputs.push(control);
      await service.pushClientMessage(clientFrame(`turn-${kind}`, control), io);
      if (kind === "heartbeat") {
        assert.deepEqual(leases[0].input.pendingExecIds(), [7]);
        const result = readResult(7);
        inputs.push(result);
        await service.pushClientMessage(clientFrame(`turn-${kind}`, result), io);
      }
    }
    await handle.settled;
    assert.deepEqual(leases[0].input.pendingExecIds(), [], kind);
    assert.equal(leases[0].lease.released, true, kind);
    const fromClient = sent.filter(
      (frame) => frame.type === "exec_event" && frame.fields.direction === "from_client",
    );
    assert.equal(fromClient.length, inputs.length, kind);
    for (let index = 0; index < fromClient.length; index += 1) {
      assert.deepEqual(
        Buffer.from(fromClient[index].fields.data_base64, "base64"),
        Buffer.from(inputs[index].toBinary()),
        `${kind} event ${index}`,
      );
    }
    await service.close();
  }
});

test("run service publishes a to_client abort control without adding pending", async () => {
  const { host, leases } = fakeHost();
  const service = sessionRunService({
    serveRun: async function* (services) {
      await runAgent(services, { get: () => "resources" });
      yield serverAbort(9);
    },
    host,
    runner: { run: async () => {} },
  });
  const sent = [];
  const handle = await service.startTurn(runFrame("turn-abort"), {
    send: async (type, fields) => sent.push({ type, fields }),
  });
  await handle.settled;
  const events = sent.filter((frame) => frame.type === "exec_event");
  assert.equal(events.length, 1);
  assert.equal(events[0].fields.direction, "to_client");
  const decoded = runtime.AgentServerMessage.fromBinary(
    Buffer.from(events[0].fields.data_base64, "base64"),
  );
  assert.equal(decoded.message.case, "execServerControlMessage");
  assert.equal(decoded.message.value.message.case, "abort");
  assert.equal(decoded.message.value.message.value.id, 9);
  assert.deepEqual(leases[0].input.pendingExecIds(), []);
  await service.close();
});

test("host runTurn keeps the lease and drain result observable until settlement", async () => {
  const turns = createTurnOwner({
    lifecycleId: LIFECYCLE,
    sessions: {
      createHostedSession: async ({ context }) => ({
        lifecycleId: context.lifecycleId,
        sessionId: context.sessionId,
      }),
      runTurn: async () => ({
        events: (async function* () {})(),
        settled: new Promise(() => {}),
      }),
      cancelTurn: async () => ({ status: "cancelled" }),
      closeSession: async () => {},
    },
    storage: {
      prepareSession: async (prepare) => ({ sessionId: prepare.sessionId, status: "ready", error: null }),
      consumePreparedSessionStore: async (prepared) => ({ sessionId: prepared.sessionId }),
      exportLatestCheckpoint: async () => ({ sessionId: "session-1", history: new Uint8Array(), blobs: [], lastEventId: null }),
      closeSession: async () => {},
    },
  });
  const host = createTransportApplication({
    turns,
    barrier: { checkpointBarrier: async () => ({}) },
    switches: { finishModelSwitch: async () => ({}) },
  });
  const context = { lifecycleId: LIFECYCLE, sessionId: "session-1" };
  const session = await host.openSession({
    prepare: {
      sessionId: "session-1",
      requestId: "request-1",
      initialHistory: new Uint8Array(),
      prefetchedBlobs: [],
      blobResolver: { getBlob: async () => ({ status: "not_found" }) },
      allowCreate: true,
      retryContext: "run",
      signal: new AbortController().signal,
    },
    context,
  });
  const turn = await host.runTurn({
    session,
    context,
    requestId: "request-1",
    turnId: "turn-1",
    rawRunRequest: new Uint8Array(),
    signal: new AbortController().signal,
  });
  assert.equal(host.activeTurn("session-1").turnId, "turn-1");
  assert.equal(host.activeTurn("session-1").requestId, "request-1");
  assert.equal(host.activeTurnCount(), 1);
  assert.equal(host.activeTurn("session-1").finishModelSwitch, undefined);
  turn.setLease({ resources: { get: () => "resources" } });
  turn.setDrainResult({ status: "drained", pendingExecIds: [] });
  assert.deepEqual(host.activeTurn("session-1").drainResult, { status: "drained", pendingExecIds: [] });
  turn.settle({
    status: "cancelled",
    requestId: "request-1",
    turnId: "turn-1",
    usage: null,
    error: { code: "request-cancelled", message: "switch", retry: "never" },
  });
  assert.equal(host.activeTurn("session-1"), null);
});

test("closing a session releases its lease before reopening the same session", async () => {
  const host = createTurnOwner({
    lifecycleId: LIFECYCLE,
    adapter: { async run() {} },
    storage: {
      prepareSession: async (prepare) => ({ sessionId: prepare.sessionId, status: "ready", error: null }),
      consumePreparedSessionStore: async (prepared) => runtime.createAgentSessionStore(prepared.sessionId, new runtime.InMemoryBlobStore(), new runtime.ConversationStateStructure()),
      exportLatestCheckpoint: async () => ({ history: new Uint8Array(), blobs: [] }),
      closeSession: async () => {},
    },
  });
  const context = { lifecycleId: LIFECYCLE, sessionId: "session-lease" };
  const open = () => host.openSession({
    prepare: {
      sessionId: "session-lease",
      requestId: "request-lease-open",
      initialHistory: new Uint8Array(),
      prefetchedBlobs: [],
      blobResolver: { getBlob: async () => ({ status: "not_found" }) },
      allowCreate: true,
      retryContext: "run",
      signal: new AbortController().signal,
    },
    context,
  });
  const session = await open();
  await host.acquireTurnLease({
    session,
    requestId: "request-lease-old",
    turnId: "turn-lease-old",
    accessor: { get: () => "resources" },
    signal: new AbortController().signal,
    pendingExecIds: () => [],
  });
  await host.closeSession(session);
  const reopened = await open();
  const lease = await host.acquireTurnLease({
    session: reopened,
    requestId: "request-lease-new",
    turnId: "turn-lease-new",
    accessor: { get: () => "resources" },
    signal: new AbortController().signal,
    pendingExecIds: () => [],
  });
  assert.equal(lease.resources.get(), "resources");
});

test("host settlement releases a pending session turn before its runner starts", async () => {
  const host = createTurnOwner({
    lifecycleId: LIFECYCLE,
    adapter: { async run() {} },
    storage: {
      prepareSession: async (prepare) => ({ sessionId: prepare.sessionId, status: "ready", error: null }),
      consumePreparedSessionStore: async (prepared) => runtime.createAgentSessionStore(prepared.sessionId, new runtime.InMemoryBlobStore(), new runtime.ConversationStateStructure()),
      exportLatestCheckpoint: async () => ({ history: new Uint8Array(), blobs: [] }),
      closeSession: async () => {},
    },
  });
  const context = { lifecycleId: LIFECYCLE, sessionId: "session-pending" };
  const session = await host.openSession({
    prepare: {
      sessionId: "session-pending",
      requestId: "request-pending-1",
      initialHistory: new Uint8Array(),
      prefetchedBlobs: [],
      blobResolver: { getBlob: async () => ({ status: "not_found" }) },
      allowCreate: true,
      retryContext: "run",
      signal: new AbortController().signal,
    },
    context,
  });
  const first = await host.runTurn({
    session,
    context,
    requestId: "request-pending-1",
    turnId: "turn-pending-1",
    rawRunRequest: new Uint8Array(),
    signal: new AbortController().signal,
  });
  await first.settle({
    status: "error",
    requestId: "request-pending-1",
    turnId: "turn-pending-1",
    usage: null,
    error: { code: "protocol-error", message: "runner did not start", retry: "never" },
  });
  await host.runTurn({
    session,
    context,
    requestId: "request-pending-2",
    turnId: "turn-pending-2",
    rawRunRequest: new Uint8Array(),
    signal: new AbortController().signal,
  });
  assert.equal(host.activeTurn("session-pending").turnId, "turn-pending-2");
});

test("real session host rebinds a fresh accessor for each turn and rejects the released proxy", async () => {
  const changes = [];
  const host = createTurnOwner({
    lifecycleId: LIFECYCLE,
    adapter: {
      async run() {
        await new Promise((resolve) => setTimeout(resolve, 1));
      },
    },
    onResourceChange: (event) => changes.push(event),
  });
  const store = runtime.createAgentSessionStore(
    "session-1",
    new runtime.InMemoryBlobStore(),
    new runtime.ConversationStateStructure(),
  );
  const context = { lifecycleId: LIFECYCLE, sessionId: "session-1" };
  const record = await host.sessions.createHostedSession({ context, store });

  const run = async (requestId, turnId, accessor) => {
    const conversationState = new runtime.ConversationStateStructure();
    const action = new runtime.ConversationAction({});
    const request = new runtime.AgentRunRequest({ conversationState, action });
    const hostedTurn = await host.sessions.runTurn({
      session: record,
      context,
      requestId,
      turnId,
      rawRunRequest: new Uint8Array(),
      switchRevision: null,
      signal: new AbortController().signal,
    });
    const runner = host.runnerFor("session-1", { requestId, turnId });
    await runner.run({
      ctx: runtime.createContext(),
      request,
      initialHistory: conversationState.toBinary(),
      action,
      modelDetails: new runtime.ModelDetails({ modelId: "byok-model" }),
      conversationActionManager: new runtime.ControlledConversationActionManager(),
      runOptions: {},
      checkpointHandler: {
        async handleCheckpoint() {},
        getLatestCheckpoint() {
          return undefined;
        },
      },
      listener: {
        async sendUpdate() {},
        async query() {
          throw new Error("not used");
        },
        close() {},
      },
      resources: accessor,
      blobStore: new runtime.InMemoryBlobStore(),
      mcpTools: [],
    });
    assert.equal((await hostedTurn.settled).status, "completed");
  };

  const first = { get: () => "first", entries: () => [] };
  await run("request-1", "turn-1", first);
  assert.deepEqual(
    changes.filter((change) => change.bound).map((change) => change.accessor),
    [first],
  );
  assert.deepEqual(
    changes.filter((change) => !change.bound).map((change) => change.accessor),
    [first],
  );
  assert.throws(() => record.resources.proxy.get("anything"), (error) => codeOf(error) === "stale-request");

  const second = { get: () => "second", entries: () => [] };
  await run("request-2", "turn-2", second);
  const bound = changes.filter((change) => change.bound);
  assert.equal(bound.length, 2);
  assert.equal(bound[0].accessor, first);
  assert.equal(bound[1].accessor, second);
  assert.notEqual(bound[0].accessor, bound[1].accessor);
  assert.throws(() => record.resources.proxy.get("anything"), (error) => codeOf(error) === "stale-request");
});

for (const rejected of [false, true]) test(`hosted blob writes use the native KV before checkpoint storage (rejected=${rejected})`, async () => {
  const { createHash } = require("node:crypto");
  const blobData = Buffer.from(JSON.stringify({ role: "user", content: "hosted child bytes" }));
  const blobId = createHash("sha256").update(blobData).digest();
  const snapshotBlobs = new runtime.InMemoryBlobStore();
  const clientBlobs = new runtime.InMemoryBlobStore();
  const clientWrite = clientBlobs.setBlob.bind(clientBlobs);
  let writes = 0;
  clientBlobs.setBlob = async (...args) => {
    writes += 1;
    if (rejected) throw new Error("client KV rejected write");
    await clientWrite(...args);
  };
  const checkpoint = new runtime.ConversationStateStructure({ rootPromptMessagesJson: [blobId] });
  const host = createTurnOwner({ lifecycleId: LIFECYCLE, adapter: {
    async run({ ctx, blobStore, checkpointHandler }) {
      await blobStore.setBlob(ctx, blobId, blobData);
      assert.deepEqual(Buffer.from(await clientBlobs.getBlob(ctx, blobId)), blobData);
      assert.equal(await snapshotBlobs.getBlob(ctx, blobId), undefined,
        "a live KV write must not commit server snapshot bytes");
      await checkpointHandler.handleCheckpoint(ctx, checkpoint);
      assert.deepEqual(Buffer.from(await snapshotBlobs.getBlob(ctx, blobId)), blobData);
    },
  } });
  const store = runtime.createAgentSessionStore("session-1", snapshotBlobs, new runtime.ConversationStateStructure());
  const context = { lifecycleId: LIFECYCLE, sessionId: "session-1" };
  const record = await host.sessions.createHostedSession({ context, store });
  const hostedTurn = await host.sessions.runTurn({ session: record, context, requestId: "request-1", turnId: "turn-1",
    rawRunRequest: new Uint8Array(), switchRevision: null, signal: new AbortController().signal });
  const conversationState = new runtime.ConversationStateStructure();
  const action = new runtime.ConversationAction({});
  const runner = host.runnerFor("session-1", { requestId: "request-1", turnId: "turn-1" });
  const running = runner.run({ ctx: runtime.createContext(),
    request: new runtime.AgentRunRequest({ conversationState, action }), initialHistory: conversationState.toBinary(),
    action, modelDetails: new runtime.ModelDetails({ modelId: "byok-model" }),
    conversationActionManager: new runtime.ControlledConversationActionManager(), runOptions: {},
    checkpointHandler: { async handleCheckpoint() {}, getLatestCheckpoint() {} },
    listener: { async sendUpdate() {}, async query() { throw new Error("not used"); }, close() {} },
    resources: { get: () => "resources", entries: () => [] }, blobStore: clientBlobs, mcpTools: [],
  });
  await running;
  const result = await hostedTurn.settled;
  assert.equal(writes, 1);
  assert.equal(result.status, rejected ? "error" : "completed");
  if (rejected) {
    assert.match(result.error.message, /client KV rejected write/);
    assert.equal(await snapshotBlobs.getBlob(runtime.createContext(), blobId), undefined);
    assert.equal(record.store.getConversationState().rootPromptMessagesJson.length, 0);
  }
  await host.sessions.closeLifecycle();
});

async function forwardClientCases(cases, options = {}) {
  const host = options.host ?? fakeHost().host;
  const frame = options.frame ?? runFrame("turn-matrix");
  const received = [];
  const service = sessionRunService({
    serveRun: async function* (services, requests) {
      await runAgent(services, { get: () => "resources" });
      for await (const message of requests) {
        if (message.message?.case === "runRequest") continue;
        received.push(message);
        if (received.length === cases.length) return;
      }
    },
    host,
    runner: { run: async () => {} },
  });
  const sent = [];
  const io = { send: async (type, fields) => sent.push({ type, fields }) };
  const handle = await service.startTurn(frame, io);
  for (const message of cases) {
    await service.pushClientMessage(clientFrame(frame.turn_id, message, frame.session_id), io);
  }
  await handle.settled;
  await service.close();
  return { received, sent };
}

test("every AgentClientMessage case forwards its exact bytes and side effects", async () => {
  const cases = [
    new runtime.AgentClientMessage({ message: { case: "clientHeartbeat", value: {} } }),
    new runtime.AgentClientMessage({ message: { case: "prewarmRequest", value: {} } }),
    new runtime.AgentClientMessage({
      message: {
        case: "kvClientMessage",
        value: new runtime.KvClientMessage({
          id: 1,
          message: { case: "setBlobResult", value: { error: null } },
        }),
      },
    }),
    readResult(4),
    clientControl("heartbeat", 4),
    new runtime.AgentClientMessage({
      message: {
        case: "interactionResponse",
        value: new runtime.InteractionResponse({
          id: 2,
          result: {
            case: "webFetchRequestResponse",
            value: { result: { case: "approved", value: {} } },
          },
        }),
      },
    }),
    new runtime.AgentClientMessage({
      message: {
        case: "conversationAction",
        value: new runtime.ConversationAction({
          action: { case: "cancelAction", value: { reason: "user" } },
        }),
      },
    }),
  ];
  const { received, sent } = await forwardClientCases(cases);
  assert.equal(received.length, cases.length);
  for (let index = 0; index < cases.length; index += 1) {
    assert.deepEqual(
      Buffer.from(received[index].toBinary()),
      Buffer.from(cases[index].toBinary()),
      `case ${cases[index].message.case}`,
    );
  }
  const execEvents = sent.filter((frame) => frame.type === "exec_event");
  assert.deepEqual(
    execEvents.map((frame) => frame.fields.direction),
    ["from_client", "from_client"],
  );
  const turnEnd = sent.filter((frame) => frame.type === "turn_end");
  assert.equal(turnEnd.length, 1);
  assert.equal(turnEnd[0].fields.outcome, "cancelled");
  assert.equal(turnEnd[0].fields.error.code, "request-cancelled");
});

test("a cancelled wakeup suppresses a completion its checkpoint already carries", async () => {
  const messageId = "completion-message";
  const completions = [{ taskId: "child-1", kind: 2, status: 1, reason: 1, title: "Review", toolCallId: "task-call" }];
  const action = () => new runtime.ConversationAction({
    action: { case: "backgroundTaskCompletionAction", value: { completions: completions.map(item => ({ ...item })) } },
  });
  const appended = new runtime.AgentServerMessage({
    message: {
      case: "interactionUpdate",
      value: {
        message: {
          case: "userMessageAppended",
          value: {
            userMessage: {
              messageId, simulatedMsgReason: 3,
              simulatedMessageMetadata: { taskId: "child-1", toolCallId: "task-call" },
            },
          },
        },
      },
    },
  });
  const items = new Map();
  const seen = [];
  let appendedSeen = 0;
  const { host } = fakeHost();
  const service = sessionRunService({
    host,
    completionItems: items,
    runner: { run: async () => {} },
    serveRun: async function* (_services, requests) {
      const iterator = requests[Symbol.asyncIterator]();
      const first = await iterator.next();
      const runs = first.value.message.value.action;
      seen.push(runs.action.value.completions.map(item => Boolean(item.recordOnly)));
      if (seen.length > 1) return;
      yield appended;
      for await (const message of iterator) {
        if (message.message.case === "conversationAction" &&
            message.message.value.action.case === "cancelAction") return;
      }
    },
  });
  function requestFrame(turnId, state) {
    const request = new runtime.AgentRunRequest({
      conversationState: new runtime.ConversationStateStructure(state),
      action: action(),
    });
    return {
      lifecycle_id: LIFECYCLE,
      request_id: `request-${turnId}`,
      session_id: "session-1",
      turn_id: turnId,
      data_base64: Buffer.from(new runtime.AgentClientMessage({ message: { case: "runRequest", value: request } }).toBinary()).toString("base64"),
    };
  }
  const io = {
    async send(type) {
      if (type === "server_message") appendedSeen += 1;
    },
  };
  try {
    const first = await service.startTurn(requestFrame("turn-1", {}), io);
    while (appendedSeen === 0) await new Promise(resolve => setTimeout(resolve, 1));
    assert.deepEqual(seen[0], [false]);
    assert.equal(items.get(JSON.stringify(["background-completion", "session-1", 2, 1, "child-1", "task-call"])), messageId);
    const cancel = new runtime.AgentClientMessage({
      message: { case: "conversationAction", value: { action: { case: "cancelAction", value: { reason: "user" } } } },
    });
    await service.pushClientMessage({ ...requestFrame("turn-1", {}), data_base64: Buffer.from(cancel.toBinary()).toString("base64") }, io);
    assert.equal((await first.settled).outcome, "cancelled");

    const replay = await service.startTurn(requestFrame("turn-2", { recentUserMessageIds: [messageId] }), io);
    assert.equal((await replay.settled).outcome, "completed");
    assert.deepEqual(seen[1], [true]);

    const rewound = await service.startTurn(requestFrame("turn-3", { recentUserMessageIds: ["another-message"] }), io);
    assert.equal((await rewound.settled).outcome, "completed");
    assert.deepEqual(seen[2], [false]);
  } finally {
    await service.close();
  }
});

test("all 3.27 ExecClientMessage result cases forward exact bytes", async () => {
  const cases = EXEC_CLIENT_CASES.map(execClientMessage);
  const { received } = await forwardClientCases(cases);
  assert.equal(received.length, cases.length);
  for (let index = 0; index < cases.length; index += 1) {
    assert.deepEqual(
      Buffer.from(received[index].toBinary()),
      Buffer.from(cases[index].toBinary()),
      cases[index].message.value.message.case,
    );
  }
});

test("all 3.27 ExecServerMessage argument cases reach the client unchanged", async () => {
  const cases = EXEC_SERVER_CASES.map(execServerMessage);
  const { host } = fakeHost();
  const sent = [];
  const service = sessionRunService({
    serveRun: async function* (_services, requests) {
      for await (const message of requests) {
        if (message.message?.case === "runRequest") break;
      }
      for (const message of cases) yield message;
    },
    host,
    runner: { run: async () => {} },
  });
  const io = { send: async (type, fields) => sent.push({ type, fields }) };
  const turn = await service.startTurn(runFrame("turn-exec-server"), io);
  await turn.settled;
  await service.close();
  const messages = sent
    .filter((entry) => entry.type === "server_message")
    .map((entry) => runtime.AgentServerMessage.fromBinary(Buffer.from(entry.fields.data_base64, "base64")));
  assert.equal(messages.length, cases.length);
  for (let index = 0; index < cases.length; index += 1) {
    assert.deepEqual(
      Buffer.from(messages[index].toBinary()),
      Buffer.from(cases[index].toBinary()),
      cases[index].message.value.message.case,
    );
  }
});

test("background completion actions reach serveRun unchanged on initial and active Runs", async () => {
  const completions = [
    { taskId: "shell-exit", kind: 1, status: 1, reason: 1, title: "Build", toolCallId: "shell-call" },
    { taskId: "shell-failed", kind: 1, status: 2, reason: 1, detail: "exit_code=1", outputPath: "/tmp/build.log" },
    { taskId: "shell-progress", kind: 1, status: 1, reason: 2 },
    {
      taskId: "child-exit", kind: 2, status: 1, reason: 1,
      title: "Review", detail: "Child result", outputPath: "/tmp/child.jsonl",
      toolCallId: "task-call", subagentId: "child-exit", threadId: "thread",
      notificationContext: 1, completedAtMs: 123n, recordOnly: true,
    },
  ];
  const action = new runtime.ConversationAction({
    action: {
      case: "backgroundTaskCompletionAction",
      value: { completions, systemReminder: "runtime context", requestContext: { env: { timeZone: "UTC" } } },
    },
  });
  const run = runMessage();
  run.message.value.action = action;
  const frame = { ...runFrame("shell-completion"), data_base64: Buffer.from(run.toBinary()).toString("base64") };
  const expected = Buffer.from(action.toBinary());
  const observed = [];
  const { host } = fakeHost();
  const service = sessionRunService({
    host,
    serveRun: async function* (_services, requests) {
      for await (const message of requests) {
        const value = message.message.case === "runRequest" ? message.message.value.action : message.message.value;
        observed.push(Buffer.from(value.toBinary()));
        if (observed.length === 2) return;
      }
    },
    runner: { run: async () => {} },
  });
  const io = { send: async () => {} };
  try {
    const turn = await service.startTurn(frame, io);
    const update = new runtime.AgentClientMessage({ message: { case: "conversationAction", value: action } });
    await service.pushClientMessage(clientFrame(frame.turn_id, update, frame.session_id), io);
    await turn.settled;
    assert.deepEqual(observed, [expected, expected]);
  } finally {
    await service.close();
  }
});

test("every ConversationAction variant forwards its exact bytes", async () => {
  const variants = [
    "userMessageAction",
    "resumeAction",
    "cancelAction",
    "summarizeAction",
    "shellCommandAction",
    "startPlanAction",
    "executePlanAction",
    "asyncAskQuestionCompletionAction",
    "cancelSubagentAction",
    "backgroundTaskCompletionAction",
    "backgroundShellAction",
    "backgroundSubagentAction",
    "subscriptionNotificationAction",
    "goalContinuationAction",
    "injectContextAction",
  ];
  const cases = variants.map(
    (actionCase) =>
      new runtime.AgentClientMessage({
        message: {
          case: "conversationAction",
          value: new runtime.ConversationAction({
            action: { case: actionCase, value: {} },
          }),
        },
      }),
  );
  const { received, sent } = await forwardClientCases(cases);
  assert.equal(received.length, cases.length);
  for (let index = 0; index < cases.length; index += 1) {
    assert.deepEqual(
      Buffer.from(received[index].toBinary()),
      Buffer.from(cases[index].toBinary()),
      variants[index],
    );
  }
  assert.equal(sent.some((frame) => frame.type === "exec_event"), false);
});

test("steer does not guess a generation before the hosted runner registers it", async () => {
  const { host } = fakeHost();
  let receivedAction;
  const service = sessionRunService({
    serveRun: async function* (_services, requests) {
      for await (const message of requests) {
        if (message.message?.case === "runRequest") continue;
        receivedAction = message;
        return;
      }
    },
    host,
    runner: { run: async () => {} },
  });
  const turnId = "turn-steer-target";
  const requestId = `request-${turnId}`;
  const steer = new runtime.AgentClientMessage({
    message: {
      case: "conversationAction",
      value: new runtime.ConversationAction({
        action: {
          case: "injectContextAction",
          value: {
            injectionId: "injection-1",
            expectedRunId: requestId,
            payload: {
              case: "userContext",
              value: { userMessage: { text: "steer now", messageId: "injection-1" } },
            },
          },
        },
      }),
    },
  });
  const handle = await service.startTurn(runFrame(turnId), { send: async () => {} });
  await service.pushClientMessage(clientFrame(turnId, steer), { send: async () => {} });
  await handle.settled;
  assert.equal(receivedAction.message.value.action.value.expectedRunId, requestId);
  assert.equal(receivedAction.message.value.action.value.payload.value.userMessage.text, "steer now");
  await service.close();
});

test("the runRequest first frame is queued once with its exact bytes and no exec or cancel side effects", async () => {
  const message = richRunMessage();
  const frameBytes = Buffer.from(message.toBinary());
  const frame = {
    lifecycle_id: LIFECYCLE,
    request_id: "request-turn-run-frame",
    session_id: "session-run-frame",
    turn_id: "turn-run-frame",
    data_base64: frameBytes.toString("base64"),
  };
  const { host, leases } = fakeHost();
  const observed = {};
  const service = sessionRunService({
    serveRun: async function* (services, requests) {
      observed.queueItems = requests.length;
      observed.queueBytes = requests.bytes;
      let index = 0;
      for await (const received of requests) {
        if (index === 0) {
          observed.first = received;
          await runAgent(services, { get: () => "run-resources" });
          observed.pendingAfterRunFrame = leases[0].input.pendingExecIds();
          yield execServerRead(5);
          observed.pendingAfterExec = leases[0].input.pendingExecIds();
        } else {
          observed.second = received;
          observed.pendingAfterResult = leases[0].input.pendingExecIds();
          return;
        }
        index += 1;
      }
    },
    host,
    runner: { run: async () => {} },
  });
  const sent = [];
  const io = { send: async (type, fields) => sent.push({ type, fields }) };
  const handle = await service.startTurn(frame, io);
  await new Promise((resolve) => setTimeout(resolve, 10));
  await service.pushClientMessage(clientFrame("turn-run-frame", readResult(5), "session-run-frame"), io);
  await handle.settled;
  await service.close();

  assert.equal(observed.queueItems, 1);
  assert.equal(observed.queueBytes, frameBytes.length);
  assert.equal(observed.first.message.case, "runRequest");
  assert.deepEqual(Buffer.from(observed.first.toBinary()), frameBytes);
  assert.equal(observed.first.message.value.action.action.case, "userMessageAction");
  assert.equal(observed.first.message.value.conversationId, "conversation-matrix");
  assert.deepEqual(observed.pendingAfterRunFrame, []);
  assert.deepEqual(observed.pendingAfterExec, [5]);
  assert.deepEqual(observed.pendingAfterResult, []);
  assert.deepEqual(observed.second.message.case, "execClientMessage");
  const execEvents = sent.filter((entry) => entry.type === "exec_event");
  assert.deepEqual(
    execEvents.map((entry) => entry.fields.direction),
    ["to_client", "from_client"],
  );
  assert.deepEqual(
    Buffer.from(execEvents[1].fields.data_base64, "base64"),
    Buffer.from(readResult(5).toBinary()),
  );
  const turnEnd = sent.filter((entry) => entry.type === "turn_end");
  assert.equal(turnEnd.length, 1);
  assert.equal(turnEnd[0].fields.outcome, "completed");
  assert.equal(turnEnd[0].fields.error, null);
  assert.equal(leases[0].lease.released, true);
  assert.equal(leases[0].lease.cancelled, null);
});


test("RPC errors use the extracted ConnectError class and code", async () => {
  for (const [code, expected] of [["permission_denied", runtime.Code.PermissionDenied], ["resource_exhausted", runtime.Code.ResourceExhausted], ["deadline_exceeded", runtime.Code.DeadlineExceeded], ["unavailable", runtime.Code.Unavailable]]) {
    const { client } = toolClient(() => ({ data_base64: null, error: { code, message: "backend failure", retry: "never" } }));
    await assert.rejects(client.runWebSearch(Buffer.from([10, 1, 113])), error => error instanceof runtime.ConnectError && error.code === expected && error.rawMessage === "backend failure");
  }
});

test("empty WebFetch response remains an unset oneof for the official runtime", async () => {
  const { client } = toolClient(() => ({ data_base64: "", error: null }));
  assert.deepEqual(await client.runWebFetch(Buffer.from([10, 1, 117])), { result: { case: undefined } });
});

test("missing initial action is rejected without cancelling the current turn", { timeout: 5000 }, async (t) => {
  const { service, nodes } = await independentRunTree(t);
  const parent = nodes.get("parent");
  const message = runMessage();
  message.message.value.action = undefined;
  const invalidFrame = { ...runFrame("invalid-next-turn", "parent"), data_base64: Buffer.from(message.toBinary()).toString("base64") };
  const rejected = await service.startTurn(invalidFrame, parent.io);
  assert.equal(rejected.admitted, false);
  const admission = parent.frames.find((frame) => frame.type === "turn_admission" && frame.fields.turn_id === "invalid-next-turn");
  assert.equal(admission.fields.status, "rejected");
  assert.equal(admission.fields.error.code, "protocol-error");
  assert.match(admission.fields.error.message, /no action/);
  assert.equal(parent.signal.aborted, false);
  parent.inference.resolve();
  await parent.toolSent.promise;
  await service.pushClientMessage(clientFrame("parent", readResult(7), "parent"), parent.io);
  assert.equal((await parent.toolReceived.promise).message.case, "execClientMessage");
  parent.finish.resolve();
  assert.equal((await parent.handle.settled).outcome, "completed");
});


test("a disconnected lease releases without inventing Exec completion", { timeout: 1000 }, async () => {
  const { createResourceProvider } = require("../../patches/resources.mjs");
  const provider = createResourceProvider();
  const session = { sessionId: "disconnected-child" };
  const first = await provider.acquireTurnLease({ session, requestId: "old-request", turnId: "old-turn", accessor: { get: () => "old" }, pendingExecIds: () => [7] });
  await first.cancel({ code: "user" });
  const draining = first.drain();
  await first.cancel({ code: "client-disconnected" });
  assert.deepEqual(await draining, { status: "disconnected", pendingExecIds: [7] });
  await first.release();
  const second = await provider.acquireTurnLease({ session, requestId: "new-request", turnId: "new-turn", accessor: { get: () => "new" }, pendingExecIds: () => [] });
  assert.equal(second.resources.get(), "new");
  assert.deepEqual(await second.drain(), { status: "drained", pendingExecIds: [] });
  await second.release();
});

for (const kind of ["root", "child"]) test(`${kind} turns keep the resident official session; Revert replaces its history`, { timeout: 5000 }, async () => {
  const histories = [];
  const storage = {
    async prepareSession(input) { return { ...input, status: "ready", error: null }; },
    async consumePreparedSessionStore(input) {
      return runtime.createAgentSessionStore(input.sessionId, new runtime.InMemoryBlobStore(), runtime.ConversationStateStructure.fromBinary(input.initialHistory));
    },
    async exportLatestCheckpoint() { throw new Error("not used"); },
    async closeSession() {},
  };
  const host = createTurnOwner({ lifecycleId: LIFECYCLE, storage, adapter: { async run(args) {
    histories.push(args.conversationState.clone());
    const state = args.conversationState.clone();
    state.rootPromptMessagesJson.push(Buffer.from(JSON.stringify({ role: "assistant", content: `reply-${histories.length}` })));
    await args.checkpointHandler.handleCheckpoint(args.ctx, state);
  } } });
  const service = createRunService({ serveRun: runtime.serveRun, createContext: runtime.createContext,
    codecs: runtime, turns: host });
  const run = async (id, state) => {
    const message = richRunMessage();
    message.message.value.conversationId = "session-1";
    message.message.value.conversationState = state;
    const frame = { ...runFrame(id), data_base64: Buffer.from(message.toBinary()).toString("base64"),
      conversation_identity: kind === "child" ? {
        subagent_kind: "generalPurpose", parent_conversation_id: "parent-session",
        parent_tool_call_id: id, root_conversation_id: "parent-session",
      } : null,
    };
    const io = { async send(type, fields) {
      if (type !== "server_message") return;
      const output = runtime.AgentServerMessage.fromBinary(Buffer.from(fields.data_base64, "base64"));
      if (output.message.case !== "kvServerMessage" || output.message.value.message.case !== "setBlobArgs") return;
      const acknowledgement = new runtime.AgentClientMessage({ message: {
        case: "kvClientMessage", value: { id: output.message.value.id, message: { case: "setBlobResult", value: {} } },
      } });
      await service.pushClientMessage(clientFrame(id, acknowledgement), io);
    } };
    const turn = await service.startTurn(frame, io);
    assert.equal((await turn.settled).outcome, "completed");
  };
  try {
    const initial = new runtime.ConversationStateStructure();
    await run("resident-1", initial);
    const first = host.sessions.get("session-1");
    const checkpoint = first.store.getConversationState().clone();
    const cursor = first.events.getLastEventId();
    await run("resident-2", checkpoint);
    assert.equal(host.sessions.get("session-1"), first, "ordinary continuation retains event log and interaction registry");
    assert.ok(first.events.getLastEventId() > cursor);
    assert.deepEqual(histories[1].toBinary(), checkpoint.toBinary());
    await run("revert", initial);
    assert.notEqual(host.sessions.get("session-1"), first, "explicit client history replacement starts a new session state");
    assert.deepEqual(histories[2].toBinary(), initial.toBinary(), "reverted assistant turns must not enter the next model run");
  } finally {
    await service.close();
    await host.sessions.closeLifecycle();
  }
});

test("failed session setup after admission settles through turn_end once", async () => {
  const { host } = fakeHost();
  const open = host.openSession;
  let fail = true;
  host.openSession = async input => {
    if (fail) throw new Error("admission failed");
    return open(input);
  };
  const service = sessionRunService({ host, serveRun: async function* () {}, runner: { async run() {} } });
  try {
    const sent = [];
    const rejected = await service.startTurn(runFrame("rejected"), { async send(type, fields) { sent.push([type, fields]); } });
    assert.equal(rejected.admitted, true);
    const settlement = await rejected.settled;
    assert.equal(settlement.outcome, "error");
    assert.match(settlement.error.message, /admission failed/);
    assert.deepEqual(sent.map(([type]) => type), ["turn_admission", "turn_end"]);
    await new Promise(resolve => setImmediate(resolve));
    fail = false;
    const accepted = await service.startTurn(runFrame("accepted"), { async send() {} });
    assert.equal((await accepted.settled).outcome, "completed");
  } finally { await service.close(); }
});
