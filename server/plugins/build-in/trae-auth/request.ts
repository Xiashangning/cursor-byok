/** 把宿主的规范 LLM 请求投影成 Trae `llm_utils_chat` 信封。 */
import { object } from "cursor-byok:json";
import type { LlmContentPart, LlmMessage, LlmRequest } from "cursor-byok:provider";
import type { ModelSnapshot } from "cursor-byok:model";

const DEFAULT_FUNCTION = "solo_work_lite";

/** 宿主档位 → Trae 客户端实际发送的线名。 */
const EFFORT_MAP: Record<string, string> = {
  low: "light",
  medium: "medium",
  high: "high",
  xhigh: "extra_high",
  max: "max",
};

function projectParts(parts: LlmContentPart[]): Record<string, unknown>[] {
  return parts.map((part) =>
    part.type === "text" ? { type: "text", text: part.text } : {
      type: "image_url",
      image_url: { url: `data:${part.mediaType};base64,${part.dataBase64}` },
    }
  );
}

function projectMessage(message: LlmMessage): Record<string, unknown> {
  switch (message.role) {
    case "system":
    case "user":
      return { role: message.role, content: projectParts(message.content) };
    case "assistant": {
      const projected: Record<string, unknown> = {
        role: "assistant",
        content: message.text === "" ? [] : [{ type: "text", text: message.text }],
      };
      if (message.toolCalls.length > 0) {
        projected["tool_calls"] = message.toolCalls.map((call) => ({
          id: call.callId,
          callId: call.callId,
          type: "function",
          function_call: {
            name: call.name,
            arguments: JSON.stringify(call.arguments),
          },
        }));
      }
      return projected;
    }
    case "tool":
      return {
        role: "tool",
        tool_call_id: message.callId,
        content: message.parts.length > 0 ? projectParts(message.parts) : message.content,
      };
  }
}

/**
 * 构造实测可用的 `llm_utils_chat` 信封。可选 OpenAI 字段
 * (max_tokens、temperature、tool_choice 等)一律不发:上游会拒绝带这些字段的 body。
 */
export function buildRequestBody(
  model: ModelSnapshot,
  request: LlmRequest,
): string {
  const messages: Record<string, unknown>[] = [];
  if (request.instructions !== "") {
    messages.push({
      role: "system",
      content: [{ type: "text", text: request.instructions }],
    });
  }
  for (const message of request.messages) {
    messages.push(projectMessage(message));
  }
  const effort = request.reasoning.enabled && request.reasoning.effort !== null
    ? EFFORT_MAP[request.reasoning.effort]
    : undefined;
  const configName = object(model.privateData)?.["configName"];
  const fn = object(model.privateData)?.["function"];
  return JSON.stringify({
    messages,
    model: typeof configName === "string" ? configName : model.id,
    config_name: typeof configName === "string" ? configName : model.id,
    function: typeof fn === "string" ? fn : DEFAULT_FUNCTION,
    stream: true,
    ...(request.tools.length > 0
      ? {
        tools: request.tools.map((tool) => ({
          type: "function",
          function: {
            name: tool.name,
            description: tool.description,
            parameters: JSON.stringify(tool.parameters),
          },
        })),
      }
      : {}),
    ...(effort !== undefined ? { reasoning_effort: effort } : {}),
  });
}
