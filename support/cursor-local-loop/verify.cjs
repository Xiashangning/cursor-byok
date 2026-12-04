"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const localLoop = require("./index.cjs");
const { assertInheritedLock } = require("./bridge/main.cjs");

const manifest = localLoop.manifest;
assert.equal(manifest.formatVersion, 2);
const sources = require("./client-sources.json");
assert.equal(sources.clientVersion, "3.27.22");
assert.equal(sources.sources.length, 4);
assert.deepEqual(
  sources.sources.map((source) => source.target).sort(),
  ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"],
);
for (const source of sources.sources) {
  assert.match(source.url, /^https:\/\/downloads\.cursor\.com\/production\/[0-9a-f]{40}\//);
  assert.match(source.sha256, /^[0-9a-f]{64}$/);
}
assert.equal(manifest.clientVersion, "3.27.22");
assert.ok(["darwin-arm64", "darwin-x64", "linux-x64", "linux-arm64"].includes(manifest.target));
assert.ok(["macos-app", "unpacked-app", "appimage", "resources-app"].includes(manifest.sourceLayout));
assert.equal(manifest.extraction.captureCount, 103);
assert.equal(manifest.extraction.captures.length, manifest.extraction.captureCount);
assert.deepEqual(manifest.sourcePatches.map((patch) => patch.id), [
  "runtime.ide-subagents.v1",
  "runtime.explicit-clients.v3",
  "runtime.early-shell-completion.v1",
  "runtime.debug-mode-context.v1",
  "runtime.no-cursor-guide.v1",
]);

const runtime = fs.readFileSync(path.join(__dirname, "generated/runtime.cjs"), "utf8");
assert.ok(runtime.includes("BYOK local-loop requires explicit toolAvailability"));
assert.ok(!runtime.includes("BYOK local-loop requires hostContinuesGoals=false"));
assert.ok(runtime.includes("services.agentClient.run(ctx,conversationState"));
assert.ok(!runtime.includes("services.hostedSessionRunner"));
assert.ok(!runtime.includes("agent harness: unsupported AgentClientMessage case"));
assert.ok(!runtime.includes("includeCursorGuideSubagent:true"));
assert.equal(runtime.split("includeCursorGuideSubagent:false").length - 1, 3);

for (const capture of manifest.extraction.captures) {
  assert.notEqual(localLoop[capture.exported], undefined, `${capture.exported} must be exported`);
  assert.match(capture.anchorContextSha256, /^[0-9a-f]{64}$/);
  assert.ok(capture.anchor.length > 0);
  for (const dependency of capture.dependencies) {
    assert.ok(manifest.extraction.captures.some((entry) => entry.exported === dependency));
  }
}

assert.deepEqual(localLoop.BYOK_TOOL_AVAILABILITY, {
  webSearch: true,
  webFetch: true,
  generateImage: false,
  connectScm: false,
  xSearch: false,
  goalTools: true,
});
assert.ok(Object.isFrozen(localLoop.BYOK_TOOL_AVAILABILITY));

const inferenceClient = { async *runInference() {} };
const agentToolsClient = { runWebSearch: async () => new Uint8Array(), runWebFetch: async () => new Uint8Array() };
const sendMessageToAgent = async () => { throw new Error("no active child in verification"); };
const client = localLoop.createByokAgentClient({ inferenceClient, agentToolsClient, sendMessageToAgent });
assert.ok(client instanceof localLoop.LocalLoopAgentClient);
assert.ok(
  localLoop.createByokAgentAdapter({ inferenceClient, agentToolsClient, sendMessageToAgent }) instanceof
    localLoop.AgentClientHostAdapter,
);
assert.equal(new localLoop.BoundedConversationActionMailbox(1).length, 0);
assert.throws(() => localLoop.createByokAgentClient({ agentToolsClient }), /inferenceClient\.runInference/);
assert.throws(
  () => localLoop.createManagedLocalAgentClient({ inferenceClient, agentToolsClient }),
  /explicit toolAvailability/,
);
assert.doesNotThrow(() =>
  localLoop.createManagedLocalAgentClient({
    inferenceClient,
    agentToolsClient,
    toolAvailability: {},
    hostContinuesGoals: true,
  }),
);

const Parser = require("./generated/node_modules/tree-sitter");
const Bash = require("./generated/node_modules/tree-sitter-bash");
const parser = new Parser();
parser.setLanguage(Bash);
assert.equal(parser.parse("echo local-loop-ok").rootNode.type, "program");

const inference = new localLoop.InferenceStreamRequest({ modelId: "byok-smoke" });
assert.equal(localLoop.InferenceStreamRequest.fromBinary(inference.toBinary()).modelId, "byok-smoke");
const append = new localLoop.BidiAppendRequest({ data: "00" });
assert.equal(localLoop.BidiAppendRequest.fromBinary(append.toBinary()).data, "00");

const lockDirectory = fs.mkdtempSync(path.join(os.tmpdir(), "local-loop-lock-"));
const lockPath = path.join(lockDirectory, "local-loop.lock");
fs.writeFileSync(lockPath, "");
const fd = fs.openSync(lockPath, "r");
try {
  const identity = assertInheritedLock(fd);
  assert.deepEqual(assertInheritedLock(fd, identity), identity);
  assert.throws(() => assertInheritedLock(fd, { dev: identity.dev, ino: `${identity.ino}0` }), /does not match/);
} finally {
  fs.closeSync(fd);
  fs.rmSync(lockDirectory, { recursive: true, force: true });
}

(async () => {
  const { createRunService } = require("./bridge/run.cjs");
  let runnerCalls = 0;
  let completed = null;
  const runtimeService = createRunService({
    serveRun: localLoop.serveRun,
    createContext: localLoop.createContext,
    hostedSessionRunner: {
      run: async (args) => {
        runnerCalls += 1;
        assert.ok(args.initialHistory instanceof Uint8Array);
      },
    },
    codecs: {
      AgentClientMessage: localLoop.AgentClientMessage,
      AgentServerMessage: localLoop.AgentServerMessage,
    },
  });
  const message = new localLoop.AgentClientMessage({
    message: {
      case: "runRequest",
      value: new localLoop.AgentRunRequest({
        conversationState: new localLoop.ConversationStateStructure(),
        action: new localLoop.ConversationAction({}),
      }),
    },
  });
  const handle = await runtimeService.startTurn(
    {
      request_id: "verify-request",
      session_id: "verify-session",
      turn_id: "verify-turn",
      data_base64: Buffer.from(message.toBinary()).toString("base64"),
    },
    {
      send: async (type, fields) => {
        if (type === "turn_end") completed = fields;
      },
      sendError: async () => {},
    },
  );
  await handle.settled;
  await runtimeService.close();
  assert.equal(runnerCalls, 1);
  assert.equal(completed.status, "completed");
  assert.equal(completed.error, null);
  console.log(JSON.stringify({ clientVersion: manifest.clientVersion, target: manifest.target, captures: manifest.extraction.captureCount, exports: Object.keys(localLoop).length, runnerCalls, turnStatus: completed.status, status: "ok" }, null, 2));
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
