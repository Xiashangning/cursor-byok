"use strict";

function createSendMessageToAgentTool({ runtime, sourceSessionId, sourceRunId, send }) {
  function toolCall(args, result) {
    return new runtime.ToolCall({
      toolCallId: args?.toolCallId,
      tool: {
        case: "sendToAgentToolCall",
        value: new runtime.SendToAgentToolCall({ args, result }),
      },
    });
  }

  return {
    toolIdentifier: "SEND_TO_AGENT",
    ownerTeam: "agent-quality",
    name: "SendMessageToAgent",
    descriptionGenerator: () =>
      "Send a steering message to one of your active child agents. Use the agent_id returned by Task/Subagent. A queued receipt confirms the current run accepted the message, not that it has processed it. A failed delivery is not retried automatically. For a completed agent use Task/Subagent resume; use interrupt=true only when you intend to stop its current run.",
    parameters: runtime.jsonSchema({
      type: "object",
      properties: {
        agent_id: { type: "string", minLength: 1 },
        message: { type: "string", minLength: 1 },
      },
      required: ["agent_id", "message"],
      additionalProperties: false,
    }),
    async execute(ctx, interactionHandler, argsStream, meta) {
      let json = "";
      for await (const chunk of argsStream) json += chunk;
      const input = JSON.parse(json);
      if (
        !input || typeof input !== "object" || Array.isArray(input) ||
        Object.keys(input).some((key) => key !== "agent_id" && key !== "message") ||
        typeof input.agent_id !== "string" || !input.agent_id.trim() ||
        typeof input.message !== "string" || !input.message.trim()
      ) {
        throw new Error("SendMessageToAgent requires non-empty agent_id and message strings");
      }
      const args = new runtime.SendToAgentArgs({
        toolCallId: meta.toolCallId,
        agentId: input.agent_id.trim(),
        message: input.message,
        delivery: "steer",
        title: "Steer child agent",
      });
      return interactionHandler.executeToolCall(ctx, toolCall(args), meta.toolCallId, async () => {
        const receipt = await send({
          sourceSessionId,
          sourceRunId,
          agentId: args.agentId,
          message: args.message,
          toolCallId: meta.toolCallId,
          signal: ctx.signal,
        });
        return new runtime.SendToAgentResult({
          result: {
            case: "success",
            value: {
              deliveredAs: receipt.status,
              message: JSON.stringify(receipt),
              recipient: { id: args.agentId, displayName: args.agentId },
            },
          },
        });
      }, (result) => toolCall(args, result));
    },
    async render(_ctx, output) {
      const result = output?.result;
      return result?.case === "success"
        ? runtime.createStringResult(result.value.message)
        : runtime.createStringResult(result?.value?.error || "Steering message was not accepted", true);
    },
    serializeError(error) {
      return toolCall(undefined, new runtime.SendToAgentResult({
        result: { case: "error", value: { error: error instanceof Error ? error.message : String(error) } },
      }));
    },
  };
}

function addSendMessageToAgent(client, runtime, send) {
  const createConfig = client.options.createAgentConfig;
  client.options.createAgentConfig = async (input) => {
    const built = await createConfig(input);
    const toolsGenerator = built.config.toolsGenerator;
    return {
      ...built,
      config: {
        ...built.config,
        toolsGenerator(props) {
          const tools = toolsGenerator(props);
          if (!tools.hasTool("TASK")) return tools;
          const flags = props.featureFlags;
          const protoName = "send_to_agent_tool_call";
          if (flags?.excludedTools?.includes(protoName)) return tools;
          if (flags?.allowedTools !== undefined && !flags.allowedTools.includes(protoName)) return tools;
          const tool = createSendMessageToAgentTool({
            runtime,
            sourceSessionId: input.runOptions.conversationId,
            sourceRunId: input.runOptions.generationUUID,
            send,
          });
          // The official identifier map has no SEND_TO_AGENT entry. Existing
          // tools already passed its allowlist; the custom tool passed above.
          // Reuse official exclusion, dynamic partitioning and MCP clamping.
          return runtime.finalizeToolSet(
            { ...props, featureFlags: { ...flags, allowedTools: undefined } },
            [...tools.getAllTools(), tool],
            tools.getDynamicToolRegistry(),
          );
        },
      },
    };
  };
  return client;
}

module.exports = Object.freeze({ createSendMessageToAgentTool, addSendMessageToAgent });
