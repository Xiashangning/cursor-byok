import type { PluginContext } from "cursor-byok:plugin";
import type {
  ProviderInvokeInput,
  ProviderOutput,
  ProviderResult,
  ProviderSupport,
} from "cursor-byok:provider";
import { HttpError, streamOpenAiResponses } from "cursor-byok:protocol/openai-responses";
import { codexModels, reasoningEfforts } from "./models.ts";
import {
  type AccountData,
  accountData,
  accountHeaders,
  EXPIRED_MESSAGE,
  quotaExhaustedPatch,
  RESOURCE_TYPE,
} from "./resources.ts";

const RESPONSES_URL = "https://chatgpt.com/backend-api/codex/responses";

/** 流内错误只有文本可用,按额度关键词分类。 */
export function isQuotaError(error: string): boolean {
  const message = error.toLowerCase();
  return message.includes("insufficient_quota") ||
    message.includes("usage_limit_reached") ||
    message.includes("exceeded your current quota") ||
    message.includes("quota_exceeded") ||
    message.includes("5-hour") ||
    message.includes("5 hour") ||
    (message.includes("429") &&
      (message.includes("quota") || message.includes("usage_limit") ||
        message.includes("insufficient")));
}

/** HTTP 失败携带状态码,429 时按额度关键词分类。 */
function isQuotaFailure(error: HttpError): boolean {
  return isQuotaError(error.body) ||
    (error.status === 429 && isQuotaError(`429 ${error.body}`));
}

function invalidResult(message: string): ProviderResult {
  return {
    status: "resource-error",
    message,
    patch: { state: { status: "invalid", message: EXPIRED_MESSAGE } },
  };
}

function requestHeaders(
  data: AccountData,
  cacheKey: string | null,
): Record<string, string> {
  const headers = accountHeaders(data, "text/event-stream");
  // Codex 后端的缓存亲和契约:session-id / thread-id / prompt_cache_key 同源;
  // 项目额外保留 x-client-request-id,避免请求落到随机分片。
  if (cacheKey !== null) {
    headers["session-id"] = cacheKey;
    headers["thread-id"] = cacheKey;
    headers["x-client-request-id"] = cacheKey;
  }
  return headers;
}

async function invoke(
  input: ProviderInvokeInput,
  output: ProviderOutput,
  context: PluginContext,
): Promise<ProviderResult> {
  if (!input.resource) {
    return {
      status: "request-error",
      message: "add a ChatGPT account before calling Codex",
    };
  }
  let data: AccountData;
  try {
    data = accountData(input.resource);
  } catch (error) {
    return invalidResult(
      error instanceof Error ? error.message : String(error),
    );
  }
  const efforts = reasoningEfforts(input.model);
  const reasoning = input.request.reasoning;
  const effort = reasoning.effort !== null && efforts.includes(reasoning.effort)
    ? reasoning.effort
    : null;
  try {
    await streamOpenAiResponses(
      {
        url: RESPONSES_URL,
        model: input.model.id,
        // Codex 订阅端点不接受 max_output_tokens;fast 档位经协议库映射为
        // service_tier: "priority" 后透传。
        request: {
          ...input.request,
          reasoning: { enabled: reasoning.enabled, effort },
          maxOutputTokens: null,
        },
        headers: requestHeaders(data, input.request.cacheKey),
        // Codex Responses 支持 assistant message phase,必须逐轮原样回传。
        assistantPhase: true,
      },
      output,
      context,
    );
    return { status: "completed" };
  } catch (error) {
    if (error instanceof HttpError) {
      if (error.status === 401) return invalidResult(error.message);
      if (isQuotaFailure(error)) {
        return {
          status: "resource-error",
          message: error.message,
          patch: quotaExhaustedPatch(data, error.body),
        };
      }
      return { status: "request-error", message: error.message };
    }
    const message = error instanceof Error ? error.message : String(error);
    if (isQuotaError(message)) {
      return {
        status: "resource-error",
        message,
        patch: quotaExhaustedPatch(data, message),
      };
    }
    return { status: "request-error", message };
  }
}

export const codexProvider: ProviderSupport = {
  id: "codex",
  displayName: "OpenAI Codex",
  description: {
    "en-US": "ChatGPT subscription access through the official Codex Responses API.",
    "zh-CN": "通过官方 Codex Responses API 使用 ChatGPT 订阅。",
  },
  providerType: "openai",
  resourceType: RESOURCE_TYPE,
  models: codexModels,
  invoke,
};
