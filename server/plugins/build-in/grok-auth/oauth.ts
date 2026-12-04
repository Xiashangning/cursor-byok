import type { JsonValue, PluginContext } from "cursor-byok:plugin";
import { isSuccess } from "cursor-byok:plugin";
import { number, object, parseJsonObject, text } from "cursor-byok:json";
import type { OAuth2AddMethod, OAuth2Begin, OAuth2Poll } from "cursor-byok:resource";
import { credentialDraft } from "./resources.ts";

const CLIENT_ID = "b1a00492-073a-47ea-816f-4c329264a828";
const DEVICE_CODE_URL = "https://auth.x.ai/oauth2/device/code";
const TOKEN_URL = "https://auth.x.ai/oauth2/token";
const SCOPE = "openid profile email offline_access grok-cli:access api:access";

type Session = {
  deviceCode: string;
};

function parseSession(value: JsonValue): Session {
  const session = object(value);
  const deviceCode = text(session?.deviceCode);
  if (!deviceCode) throw new Error("Grok OAuth session is invalid");
  return { deviceCode };
}

async function begin(context: PluginContext): Promise<OAuth2Begin> {
  const response = await context.network.fetch(DEVICE_CODE_URL, {
    method: "POST",
    headers: {
      accept: "application/json",
      "content-type": "application/x-www-form-urlencoded",
    },
    body: new URLSearchParams({ client_id: CLIENT_ID, scope: SCOPE })
      .toString(),
  });
  const body = parseJsonObject(response.body);
  if (!isSuccess(response.status)) {
    throw new Error(
      `Failed to request xAI device code (HTTP ${response.status}): ${response.body}`,
    );
  }
  const deviceCode = text(body.device_code);
  const userCode = text(body.user_code);
  const verificationUrl = text(body.verification_uri);
  if (!deviceCode || !userCode || !verificationUrl) {
    throw new Error("xAI device authorization response is incomplete");
  }
  const session: Session = { deviceCode };
  return {
    session: session as unknown as JsonValue,
    userCode,
    verificationUrl,
    ...(text(body.verification_uri_complete)
      ? { verificationUrlComplete: text(body.verification_uri_complete)! }
      : {}),
    expiresAtMs: Date.now() +
      Math.max(1, number(body.expires_in) ?? 900) * 1000,
    pollIntervalMs: Math.max(1, number(body.interval) ?? 5) * 1000,
  };
}

async function poll(
  sessionValue: JsonValue,
  context: PluginContext,
): Promise<OAuth2Poll> {
  const session = parseSession(sessionValue);
  const response = await context.network.fetch(TOKEN_URL, {
    method: "POST",
    headers: {
      accept: "application/json",
      "content-type": "application/x-www-form-urlencoded",
    },
    body: new URLSearchParams({
      grant_type: "urn:ietf:params:oauth:grant-type:device_code",
      client_id: CLIENT_ID,
      device_code: session.deviceCode,
    }).toString(),
  });
  const body = parseJsonObject(response.body);
  if (isSuccess(response.status)) {
    const accessToken = text(body.access_token);
    if (!accessToken) {
      return {
        status: "failed",
        message: "xAI token response is missing access_token",
      };
    }
    return {
      status: "completed",
      resources: [
        await credentialDraft({
          accessToken,
          refreshToken: text(body.refresh_token),
          displayName: null,
        }),
      ],
    };
  }
  const code = text(body.error) ?? "";
  const message = text(body.error_description);
  switch (code) {
    case "authorization_pending":
      return { status: "pending" };
    case "slow_down":
      return { status: "slow-down" };
    case "expired_token":
      return {
        status: "failed",
        message: message ?? "Device authorization code expired",
      };
    case "access_denied":
      return { status: "denied", ...(message ? { message } : {}) };
    default:
      return {
        status: "failed",
        message: message ??
          (code
            ? `OAuth error: ${code}`
            : `xAI device authorization failed (HTTP ${response.status})`),
      };
  }
}

export const grokDeviceOAuth: OAuth2AddMethod = {
  type: "oauth2.0",
  id: "xai-device",
  displayName: {
    "en-US": "Sign in with xAI",
    "zh-CN": "使用 xAI 登录",
  },
  description: {
    "en-US": "Authorize this device with xAI, then add the resulting Grok account.",
    "zh-CN": "在 xAI 完成设备授权后,自动添加对应的 Grok 账号。",
  },
  begin,
  poll,
};
