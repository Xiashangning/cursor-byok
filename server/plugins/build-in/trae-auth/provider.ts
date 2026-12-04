import type { PluginContext } from "cursor-byok:plugin";
import type {
  ProviderInvokeInput,
  ProviderOutput,
  ProviderResult,
  ProviderSupport,
} from "cursor-byok:provider";
import { traeModels } from "./models.ts";
import {
  type AccountData,
  accountData,
  accountExpiring,
  accountPrivateData,
  EXPIRED_MESSAGE,
  latestAccountData,
  RESOURCE_TYPE,
  sharedRefreshAccessToken,
  stateForError,
} from "./resources.ts";
import { streamTraeChat, TraeChatError } from "./stream.ts";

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
      message: "add a Trae CN account before calling Trae",
    };
  }
  let account: AccountData;
  let storedAccessToken: string;
  try {
    account = accountData(input.resource);
    storedAccessToken = account.accessToken;
    account = latestAccountData(input.resource.id, account);
  } catch (error) {
    return invalidResult(
      error instanceof Error ? error.message : String(error),
    );
  }
  let rotated = account.accessToken !== storedAccessToken;
  if (accountExpiring(account)) {
    try {
      const next = await sharedRefreshAccessToken(
        input.resource.id,
        account,
        context,
      );
      if (!next) return invalidResult("Trae authorization expired");
      account = next;
      rotated = true;
    } catch (error) {
      return {
        status: "request-error",
        message: error instanceof Error ? error.message : String(error),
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
  try {
    await streamTraeChat(
      { model: input.model, request: input.request, account },
      trackedOutput,
      context,
    );
    return {
      status: "completed",
      ...(rotated ? { patch: { privateData: accountPrivateData(account) } } : {}),
    };
  } catch (error) {
    // 认证失败且尚未输出时,换新令牌整轮重试一次。
    if (
      error instanceof TraeChatError && error.kind === "authentication" &&
      !emitted && !rotated
    ) {
      try {
        const next = await sharedRefreshAccessToken(
          input.resource.id,
          account,
          context,
        );
        if (!next) return invalidResult(error.message);
        account = next;
        rotated = true;
        await streamTraeChat(
          { model: input.model, request: input.request, account },
          output,
          context,
        );
        return {
          status: "completed",
          patch: { privateData: accountPrivateData(account) },
        };
      } catch (retryError) {
        return failure(retryError, true, account);
      }
    }
    return failure(error, rotated, account);
  }
}

function failure(
  error: unknown,
  rotated: boolean,
  account: AccountData,
): ProviderResult {
  const patch = rotated ? { privateData: accountPrivateData(account) } : undefined;
  if (error instanceof TraeChatError) {
    if (error.kind !== "request") {
      return {
        status: "resource-error",
        message: error.message,
        patch: {
          ...patch,
          state: stateForError(error.kind, error.retryAfterMs),
        },
      };
    }
    return {
      status: "request-error",
      message: error.message,
      ...(patch ? { patch } : {}),
    };
  }
  return {
    status: "request-error",
    message: error instanceof Error ? error.message : String(error),
    ...(patch ? { patch } : {}),
  };
}

export const traeProvider: ProviderSupport = {
  id: "trae-cn",
  displayName: "Trae CN",
  description: {
    "en-US": "Personal Trae CN subscription access through its SOLO chat gateway.",
    "zh-CN": "通过 SOLO 聊天通道使用 Trae 国内版个人账号。",
  },
  providerType: "trae",
  resourceType: RESOURCE_TYPE,
  models: traeModels,
  invoke,
};
