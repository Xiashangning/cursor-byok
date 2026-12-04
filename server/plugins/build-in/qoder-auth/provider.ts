import type { PluginContext } from "cursor-byok:plugin";
import type {
  ProviderInvokeInput,
  ProviderOutput,
  ProviderResult,
  ProviderSupport,
} from "cursor-byok:provider";
import {
  isAuthenticationError,
  isQueuedError,
  isQuotaError,
  QoderChatError,
  streamQoderChat,
} from "./stream.ts";
import { qoderModels } from "./models.ts";
import {
  accessTokenExpiring,
  type AccountData,
  accountData,
  accountPrivateData,
  coolingPatch,
  EXPIRED_MESSAGE,
  latestAccountData,
  quotaExhaustedPatch,
  RESOURCE_TYPE,
  sharedRefreshAccessToken,
} from "./resources.ts";

const DEFAULT_RETRY_MS = 1_000;

function invalidResult(message: string, data?: AccountData): ProviderResult {
  return {
    status: "resource-error",
    message,
    patch: {
      ...(data ? { privateData: accountPrivateData(data) } : {}),
      state: { status: "invalid", message: EXPIRED_MESSAGE },
    },
  };
}

/**
 * 一轮 Qoder 调用:先做令牌预轮换,再走签名网关。
 * 访问令牌被拒时刷新并重试一次,每种结果都映射成宿主持久化的资源补丁。
 */
async function invoke(
  input: ProviderInvokeInput,
  output: ProviderOutput,
  context: PluginContext,
): Promise<ProviderResult> {
  if (!input.resource) {
    return {
      status: "request-error",
      message: "add a Qoder account before calling Qoder",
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
  if (accessTokenExpiring(data) && data.refreshToken) {
    try {
      const next = await sharedRefreshAccessToken(
        input.resource.id,
        data,
        context,
      );
      if (!next) return invalidResult("Qoder refresh token expired", data);
      data = next;
      refreshed = true;
    } catch (error) {
      return {
        status: "request-error",
        message: error instanceof Error ? error.message : String(error),
        ...(refreshed ? { patch: { privateData: accountPrivateData(data) } } : {}),
      };
    }
  }

  let emitted = false;
  const trackedOutput: ProviderOutput = {
    emit(event) {
      emitted = true;
      output.emit(event);
    },
  };

  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      await streamQoderChat(
        { model: input.model, request: input.request, data, extraParams: input.extraParams },
        trackedOutput,
        context,
      );
      data = latestAccountData(input.resource.id, data, "request");
      refreshed ||= data.accessToken !== storedAccessToken;
      return refreshed
        ? {
          status: "completed",
          patch: { privateData: accountPrivateData(data) },
        }
        : { status: "completed" };
    } catch (error) {
      data = latestAccountData(input.resource.id, data, "request");
      refreshed ||= data.accessToken !== storedAccessToken;
      if (error instanceof QoderChatError) {
        if (isAuthenticationError(error)) {
          // 网关也会在流中途拒绝过期令牌:只要还没发出事件,就换令牌重试一次。
          if (
            error.refreshableAuth && attempt === 0 && !emitted &&
            data.refreshToken
          ) {
            try {
              const next = await sharedRefreshAccessToken(
                input.resource.id,
                data,
                context,
              );
              if (!next) return invalidResult(error.message, data);
              data = next;
              refreshed = true;
              continue;
            } catch (refreshError) {
              return {
                status: "request-error",
                message: refreshError instanceof Error
                  ? refreshError.message
                  : String(refreshError),
                ...(refreshed ? { patch: { privateData: accountPrivateData(data) } } : {}),
              };
            }
          }
          return invalidResult(error.message, data);
        }
        if (isQuotaError(error)) {
          const retryAtMs = error.retryAfterMs === null
            ? undefined
            : Date.now() + error.retryAfterMs;
          return {
            status: "resource-error",
            message: error.message,
            patch: quotaExhaustedPatch(data, retryAtMs),
          };
        }
        if (isQueuedError(error)) {
          const retryAtMs = Date.now() +
            (error.retryAfterMs ?? DEFAULT_RETRY_MS);
          return {
            status: "request-error",
            message: error.message,
            patch: coolingPatch(
              data,
              retryAtMs,
              "Qoder model is queued; retry later",
            ),
          };
        }
        return {
          status: "request-error",
          message: error.message,
          ...(refreshed ? { patch: { privateData: accountPrivateData(data) } } : {}),
        };
      }
      return {
        status: "request-error",
        message: error instanceof Error ? error.message : String(error),
        ...(refreshed ? { patch: { privateData: accountPrivateData(data) } } : {}),
      };
    }
  }
  return {
    status: "request-error",
    message: "Qoder request retry limit reached",
  };
}

export const qoderProvider: ProviderSupport = {
  id: "qoder",
  displayName: "Ali Qoder",
  description: {
    "en-US": "Qoder subscription access through the official agent gateway.",
    "zh-CN": "通过官方 agent 网关使用 Qoder 订阅。",
  },
  providerType: "qoder",
  resourceType: RESOURCE_TYPE,
  models: qoderModels,
  invoke,
};
