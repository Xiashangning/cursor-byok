"use strict";

const { addSubagentContext } = require("./bridge/subagent_context.cjs");
const { addSendMessageToAgent } = require("./bridge/send_message_to_agent.cjs");

let intrinsic;
try {
  intrinsic = require("./generated/runtime.cjs");
} catch (error) {
  if (error && error.code === "MODULE_NOT_FOUND") {
    throw new Error("Cursor local-loop is not extracted. Run `npm --prefix support/cursor-local-loop run extract`.", { cause: error });
  }
  throw error;
}

// Fixed BYOK surface: web tools are advertised and proxied to Rust search/,
// Connect SCM and XSearch are disabled. GenerateImage availability is resolved
// for each turn. The client surface owns background wakeups and goal
// continuation, so the host never starts a continuation turn of its own.
const BYOK_TOOL_AVAILABILITY = Object.freeze({
  webSearch: true,
  webFetch: true,
  generateImage: false,
  connectScm: false,
  xSearch: false,
  goalTools: true,
});

function createByokAgentClient(options) {
  if (!options || typeof options.inferenceClient?.runInference !== "function") {
    throw new TypeError("createByokAgentClient requires inferenceClient.runInference");
  }
  if (!options.agentToolsClient || typeof options.agentToolsClient !== "object") {
    throw new TypeError("createByokAgentClient requires agentToolsClient");
  }
  if (typeof options.sendMessageToAgent !== "function") {
    throw new TypeError("createByokAgentClient requires sendMessageToAgent");
  }
  const client = intrinsic.createManagedLocalAgentClient({
    inferenceClient: options.inferenceClient,
    agentToolsClient: options.agentToolsClient,
    agentModule: options.agentModule,
    toolAvailability: {
      ...BYOK_TOOL_AVAILABILITY,
      get generateImage() {
        return options.generateImageEnabled?.() === true;
      },
    },
    hostContinuesGoals: false,
    metricTags: options.metricTags,
    retryLogging: options.retryLogging,
    conversationBlobClient: options.conversationBlobClient,
    getPrivacyModeEnum: options.getPrivacyModeEnum || (() => intrinsic.PrivacyMode.UNSPECIFIED),
    attachAttemptContext: options.attachAttemptContext,
  });
  return addSubagentContext(addSendMessageToAgent(client, intrinsic, options.sendMessageToAgent), intrinsic);
}

// Same adapter shape consumed by createHostedSession/runSession, without the
// client's local-loop feature gate or connect-routed decision.
function createByokAgentAdapter(options) {
  return new intrinsic.AgentClientHostAdapter(createByokAgentClient(options));
}

module.exports = Object.freeze({
  ...intrinsic,
  BYOK_TOOL_AVAILABILITY,
  createByokAgentClient,
  createByokAgentAdapter,
  get manifest() {
    return require("./generated/manifest.json");
  },
});
