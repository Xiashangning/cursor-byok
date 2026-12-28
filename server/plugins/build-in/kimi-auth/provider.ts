import type { PluginContext } from "cursor-byok:plugin";
import type {
  ProviderInvokeInput,
  ProviderOutput,
  ProviderResult,
  ProviderSupport,
} from "cursor-byok:provider";
import { HttpError, streamOpenAiResponses } from "cursor-byok:protocol/openai-responses";
import { kimiModels } from "./models.ts";
import {
  type AccountData,
  accountData,
  accountHeaders,
  EXPIRED_MESSAGE,
  isQuotaExhaustedError,
  latestAccountData,
  quotaExhaustedPatch,
  RESOURCE_TYPE,
  sharedRefreshAccessToken,
  tokenExpiring,
} from "./resources.ts";

const RESPONSES_URL = "https://api.kimi.com/coding/v1/responses";

function invalidResult(message: string): ProviderResult {
  return {
    status: "resource-error",
    message,
    patch: { state: { status: "invalid", message: EXPIRED_MESSAGE } },
  };
}

async function invoke(
  input: ProviderInvokeInput,
  output: ProviderOutput,
  context: PluginContext,
): Promise<ProviderResult> {
  if (!input.resource) {
    return {
      status: "request-error",
      message: "add a Kimi account before calling Kimi",
    };
  }
  let data: AccountData;
  let storedAccessToken: string;
  try {
    data = accountData(input.resource);
    storedAccessToken = data.accessToken;
    data = latestAccountData(input.resource.id, data);
  } catch (error) {
    return invalidResult(
      error instanceof Error ? error.message : String(error),
    );
  }
  let refreshed = data.accessToken !== storedAccessToken;

  // 令牌临期先刷新;刷新暂时不可用时继续用现有令牌,由调用结果兜底。
  if (data.refreshToken && tokenExpiring(data)) {
    try {
      const next = await sharedRefreshAccessToken(
        input.resource.id,
        data,
        context,
      );
      if (!next) return invalidResult(EXPIRED_MESSAGE);
      data = next;
      refreshed = true;
    } catch {
      // 瞬时失败不阻断调用。
    }
  }
  for (let attempt = 0;; attempt++) {
    try {
      await streamOpenAiResponses(
        {
          url: RESPONSES_URL,
          model: input.model.id,
          // Kimi Code 支持 reasoning.effort;service_tier 未验证,保持标准延迟。
          request: {
            ...input.request,
            latency: "standard",
          },
          headers: accountHeaders(data, "text/event-stream"),
        },
        output,
        context,
      );
      // 刷新过令牌时经补丁持久化,下一次调用与模型同步直接用新令牌。
      return refreshed
        ? { status: "completed", patch: { privateData: data } }
        : { status: "completed" };
    } catch (error) {
      // 月额度/5 小时额度耗尽(429 或 403 quota_exhausted):实时刷新 /usages 并按上游重置时间进入冷却。
      if (error instanceof HttpError && isQuotaExhaustedError(error.status, error.body)) {
        return {
          status: "resource-error",
          message: error.message,
          patch: await quotaExhaustedPatch(input.resource.id, data, context),
        };
      }
      // 401/403 先刷新一次再重试:令牌可能已过期或被同账号的其他客户端轮换。
      // HttpError 只在读取响应状态时抛出,此时尚未发出任何事件,重试不会重复输出。
      if (
        error instanceof HttpError &&
        (error.status === 401 || error.status === 403) &&
        attempt === 0 &&
        data.refreshToken
      ) {
        try {
          const next = await sharedRefreshAccessToken(
            input.resource.id,
            data,
            context,
          );
          if (!next) return invalidResult(error.message);
          data = next;
          refreshed = true;
          continue;
        } catch (refreshError) {
          // 刷新瞬时失败:不判定账号失效,把原因如实上报。
          return {
            status: "request-error",
            message: refreshError instanceof Error ? refreshError.message : String(refreshError),
          };
        }
      }
      if (error instanceof HttpError) {
        if (error.status === 401 || error.status === 403) {
          return invalidResult(error.message);
        }
        return { status: "request-error", message: error.message };
      }
      return {
        status: "request-error",
        message: error instanceof Error ? error.message : String(error),
      };
    }
  }
}

export const kimiProvider: ProviderSupport = {
  id: "kimi",
  displayName: "Moonshot Kimi",
  description: {
    "en-US": "Kimi for Coding subscription access through the official Kimi Code endpoint.",
    "zh-CN": "通过官方 Kimi Code 接口使用 Kimi For Coding 订阅。",
  },
  providerType: "kimi",
  resourceType: RESOURCE_TYPE,
  models: kimiModels,
  invoke,
};
