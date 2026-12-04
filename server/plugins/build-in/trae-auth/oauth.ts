import type { JsonValue, PluginContext } from "cursor-byok:plugin";
import { decodeJwtPayload, number, object, text, timestampMs } from "cursor-byok:json";
import type { BrowserOAuthAddMethod, BrowserOAuthBegin } from "cursor-byok:resource";
import { type AccountData, CLIENT_ID, credentialDraft, refreshAccessToken } from "./resources.ts";

const AUTHORIZATION_URL = "https://www.trae.cn/authorization";
const FLOW_LIFETIME_MS = 10 * 60 * 1000;

type Session = {
  machineId: string;
  deviceId: string;
};

function randomDevice(): Session {
  const random = crypto.getRandomValues(new Uint8Array(16));
  const machineId = Array.from(
    random,
    (byte) => byte.toString(16).padStart(2, "0"),
  ).join("");
  const bytes = crypto.getRandomValues(new Uint8Array(8));
  const randomDeviceId = new DataView(bytes.buffer).getBigUint64(0);
  const deviceId = String(
    1_000_000_000_000_000n + randomDeviceId % 9_000_000_000_000_000n,
  );
  return { machineId, deviceId };
}

function session(value: JsonValue): Session {
  const data = object(value);
  const machineId = text(data?.machineId);
  const deviceId = text(data?.deviceId);
  if (!machineId || !deviceId) {
    throw new Error("Trae browser authorization session is invalid");
  }
  return { machineId, deviceId };
}

function begin(
  input: { redirectUri: string; state: string },
  _context: PluginContext,
): Promise<BrowserOAuthBegin> {
  const device = randomDevice();
  const url = new URL(AUTHORIZATION_URL);
  const parameters = {
    login_version: "1",
    auth_from: "solo",
    login_channel: "native_ide",
    plugin_version: "2.3.24254",
    auth_type: "local",
    client_id: CLIENT_ID,
    redirect: "0",
    login_trace_id: crypto.randomUUID(),
    auth_callback_url: input.redirectUri,
    machine_id: device.machineId,
    device_id: device.deviceId,
    x_device_id: device.deviceId,
    x_machine_id: device.machineId,
    x_device_type: Deno.build.os === "darwin" ? "mac" : Deno.build.os,
    x_os_version: Deno.osRelease(),
    x_app_version: "3.3.65",
    x_app_type: "stable",
    hide_saas_login: "true",
  };
  for (const [name, value] of Object.entries(parameters)) {
    url.searchParams.set(name, value);
  }
  return Promise.resolve({
    session: device,
    authorizationUrl: url.toString(),
    expiresAtMs: Date.now() + FLOW_LIFETIME_MS,
    pollIntervalMs: 1_000,
  });
}

function callbackObject(value: unknown, name: string): Record<string, unknown> {
  const raw = text(value);
  if (!raw) return {};
  try {
    const parsed = object(JSON.parse(raw));
    if (!parsed) {
      throw new Error(`Trae authorization ${name} must be a JSON object`);
    }
    return parsed;
  } catch {
    throw new Error(`Trae authorization ${name} is invalid`);
  }
}

async function complete(
  sessionValue: JsonValue,
  input: { redirectUri: string; parameters: JsonValue },
  context: PluginContext,
) {
  const device = session(sessionValue);
  const parameters = object(input.parameters);
  if (!parameters) {
    throw new Error("Trae authorization callback is missing parameters");
  }
  const error = text(parameters.error_description ?? parameters.error);
  if (error) throw new Error(`Trae authorization failed: ${error}`);
  const jwt = callbackObject(parameters.userJwt, "userJwt");
  const info = callbackObject(parameters.userInfo, "userInfo");
  let data: AccountData = {
    accessToken: text(jwt.Token ?? jwt.token) ?? "",
    refreshToken: text(
      jwt.RefreshToken ?? jwt.refreshToken ?? parameters.refreshToken ??
        parameters.data,
    ),
    userId: text(info.UserID ?? info.userId ?? parameters.userId),
    displayName: text(info.ScreenName ?? info.screenName),
    machineId: device.machineId,
    deviceId: device.deviceId,
    accessExpiresAtMs: timestampMs(jwt.TokenExpireAt ?? jwt.tokenExpireAt),
    refreshExpiresAtMs: timestampMs(
      parameters.refreshExpireAt ?? jwt.RefreshExpireAt ?? jwt.refreshExpireAt,
    ),
    planType: null,
    credit: null,
  };
  if (!data.accessToken && data.refreshToken) {
    const refreshed = await refreshAccessToken(data, context);
    if (!refreshed) {
      throw new Error(
        "Trae could not exchange the authorization refresh token",
      );
    }
    data = refreshed;
  }
  if (!data.accessToken) {
    throw new Error("Trae authorization response is missing its access token");
  }
  if (data.accessExpiresAtMs === null) {
    const claims = decodeJwtPayload(data.accessToken);
    const expiresAt = number(claims?.exp);
    data.accessExpiresAtMs = expiresAt != null ? expiresAt * 1000 : null;
  }
  return [await credentialDraft(data)];
}

export const traeBrowserOAuth: BrowserOAuthAddMethod = {
  type: "oauth2.browser",
  id: "trae-cn-browser",
  displayName: {
    "en-US": "Sign in with Trae CN",
    "zh-CN": "使用 Trae 国内版登录",
  },
  description: {
    "en-US": "Authorize your personal Trae CN account in the browser. Tokens stay on this device.",
    "zh-CN": "在浏览器中授权 Trae 国内版个人账号，令牌仅保存在本机。",
  },
  callback: { path: "/authorize" },
  begin,
  complete,
};
