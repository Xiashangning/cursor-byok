import type { JsonValue, PluginContext } from "cursor-byok:plugin";
import { isSuccess } from "cursor-byok:plugin";
import { accountImportSupport } from "cursor-byok:credentials";
import {
  decodeJwtPayload,
  number,
  object,
  parseJsonObject,
  text,
  timestampMs,
  tokenFingerprint,
} from "cursor-byok:json";
import type {
  ResourceDraft,
  ResourceMetric,
  ResourcePatch,
  ResourceSnapshot,
  ResourceState,
  ResourceView,
} from "cursor-byok:resource";

export const RESOURCE_TYPE = "trae-account";
export const CLIENT_ID = "ono9krqynydwx5";
export const EXCHANGE_TOKEN_URL =
  "https://api.trae.com.cn/cloudide/api/v3/trae/oauth/ExchangeToken";
/** SOLO 聊天网关;模型目录与流式聊天共用。 */
export const CHAT_BASE_URL = "https://trae-api-cn.mchost.guru";
/** 订阅与积分查询;只读,与聊天网关不同域。 */
export const PAY_BASE_URL = "https://api.trae.cn";
export const PAY_STATUS_PATH = "/trae/api/v2/pay/ide_user_pay_status";
export const ENT_USAGE_PATH = "/trae/api/v2/pay/ide_user_ent_usage";

const ACCESS_REFRESH_SKEW_MS = 10 * 60 * 1000;
export const EXPIRED_MESSAGE = "Trae authorization expired; sign in again";

const APP_ID = "6eefa01c-1036-4c7e-9ca5-d891f63bfcd8";
const APP_VERSION = "0.1.69";
/** 数字构建号;网关按数字绑定版本代码。 */
const VERSION_CODE = "20260917";

export type AccountCredit = {
  usedCount: number | null;
  remainingCount: number | null;
  totalCount: number | null;
  updatedAtMs: number;
};

export type AccountData = {
  accessToken: string;
  refreshToken: string | null;
  userId: string | null;
  displayName: string | null;
  machineId: string;
  deviceId: string;
  accessExpiresAtMs: number | null;
  refreshExpiresAtMs: number | null;
  /** 上游官方档位名,如 Free、Pro、Pro+、Ultra、Lite。 */
  planType: string | null;
  credit: AccountCredit | null;
};

function storedCredit(value: unknown): AccountCredit | null {
  const credit = object(value);
  if (!credit) return null;
  return {
    usedCount: number(credit.usedCount),
    remainingCount: number(credit.remainingCount),
    totalCount: number(credit.totalCount),
    updatedAtMs: number(credit.updatedAtMs) ?? 0,
  };
}

/** 校验并归一一条已持久化或批量导出的账号记录。 */
export function storedAccountData(value: unknown): AccountData {
  const data = object(value);
  const accessToken = text(data?.access_token);
  const machineId = text(data?.machine_id);
  const deviceId = text(data?.device_id);
  if (!accessToken || !machineId || !deviceId) {
    throw new Error("Trae account credential or device identity is incomplete");
  }
  return {
    accessToken,
    refreshToken: text(data?.refresh_token),
    userId: text(data?.user_id),
    displayName: text(data?.display_name),
    machineId,
    deviceId,
    accessExpiresAtMs: number(data?.access_expires_at_ms),
    refreshExpiresAtMs: number(data?.refresh_expires_at_ms),
    planType: text(data?.plan_type),
    credit: storedCredit(data?.credit),
  };
}

export function accountData(resource: ResourceSnapshot): AccountData {
  return storedAccountData(resource.privateData);
}

export function accountPrivateData(
  data: AccountData,
): Record<string, JsonValue> {
  return {
    access_token: data.accessToken,
    refresh_token: data.refreshToken,
    user_id: data.userId,
    display_name: data.displayName,
    machine_id: data.machineId,
    device_id: data.deviceId,
    access_expires_at_ms: data.accessExpiresAtMs,
    refresh_expires_at_ms: data.refreshExpiresAtMs,
    plan_type: data.planType,
    credit: data.credit as unknown as JsonValue,
  };
}

export async function credentialDraft(
  data: Omit<AccountData, "userId" | "planType" | "credit"> & {
    userId: string | null;
  },
): Promise<ResourceDraft> {
  const identity = data.userId ?? await tokenFingerprint(data.accessToken);
  return {
    key: `trae-cn:${identity}`,
    privateData: accountPrivateData({ ...data, planType: null, credit: null }),
  };
}

/** 批量导出格式的对称导入:保留迁移前的档位与积分缓存。 */
export const credentialImport = accountImportSupport({
  providerName: "Trae CN",
  restore: async (account) => {
    const data = storedAccountData(account);
    const identity = data.userId ?? await tokenFingerprint(data.accessToken);
    return {
      key: `trae-cn:${identity}`,
      privateData: accountPrivateData(data),
    };
  },
});

function payloadRoot(body: unknown): Record<string, unknown> {
  const root = object(body) ?? {};
  return object(root.data) ?? root;
}

/** 档位来自 pay_status.user_pay_identity_str;数字身份只认 0 = Free。 */
export function parsePlanType(body: unknown): string | null {
  const root = payloadRoot(body);
  const label = text(root.user_pay_identity_str ?? root.userPayIdentityStr);
  if (label) return label.toUpperCase();
  const identity = number(root.user_pay_identity ?? root.userPayIdentity);
  return identity === 0 ? "FREE" : null;
}

const PLAN_BY_PRODUCT_TYPE: [number, string][] = [
  [6, "ULTRA"],
  [4, "PRO+"],
  [1, "PRO"],
  [9, "PRO"],
  [8, "LITE"],
  [0, "FREE"],
];

function productType(pack: Record<string, unknown>): number | null {
  const base = object(pack.entitlement_base_info ?? pack.entitlementBaseInfo);
  return number(
    base?.product_type ?? base?.productType ?? pack.product_type ??
      pack.productType,
  );
}

function entitlementPacks(root: Record<string, unknown>): JsonValue[] {
  const packs = root.user_entitlement_pack_list ??
    root.userEntitlementPackList;
  return Array.isArray(packs) ? packs as JsonValue[] : [];
}

/** 没有 pay_status 时,从积分包的 product_type 反推档位。 */
export function planFromPacks(body: unknown): string | null {
  const types = entitlementPacks(payloadRoot(body)).flatMap((value) => {
    const pack = object(value);
    const type = pack ? productType(pack) : null;
    return type === null ? [] : [type];
  });
  for (const [type, label] of PLAN_BY_PRODUCT_TYPE) {
    if (types.includes(type)) return label;
  }
  return null;
}

function packCredits(
  pack: Record<string, unknown>,
): { limit: number | null; used: number } {
  const base = object(pack.entitlement_base_info ?? pack.entitlementBaseInfo);
  const quota = object(base?.quota);
  const productExtra = object(base?.product_extra ?? base?.productExtra);
  const packageQuota = object(
    object(productExtra?.package_extra ?? productExtra?.packageExtra)?.quota,
  );
  const usage = object(pack.usage);
  return {
    limit: number(
      packageQuota?.credits_limit ?? packageQuota?.creditsLimit ??
        quota?.credits_limit ?? quota?.creditsLimit,
    ),
    used: number(usage?.credits_amount ?? usage?.creditsAmount) ?? 0,
  };
}

/** 官方 usage_summary 优先;缺失时按权益包的额度与用量合计。 */
export function parseCreditUsage(
  body: unknown,
  nowMs = Date.now(),
): AccountCredit | null {
  const root = payloadRoot(body);
  const summary = object(root.usage_summary ?? root.usageSummary);
  const total = number(summary?.total_amount ?? summary?.totalAmount);
  const consumed = number(summary?.consumed_amount ?? summary?.consumedAmount);
  if (total !== null && consumed !== null) {
    return {
      usedCount: Math.max(0, Math.round(consumed)),
      remainingCount: Math.max(0, Math.round(total - consumed)),
      totalCount: Math.max(0, Math.round(total)),
      updatedAtMs: nowMs,
    };
  }
  let totalCredits = 0;
  let usedCredits = 0;
  let found = false;
  for (const value of entitlementPacks(root)) {
    const pack = object(value);
    if (!pack) continue;
    const { limit, used } = packCredits(pack);
    if (limit === null) continue;
    found = true;
    totalCredits += limit;
    usedCredits += used;
  }
  if (!found) return null;
  return {
    usedCount: Math.max(0, Math.round(usedCredits)),
    remainingCount: Math.max(0, Math.round(totalCredits - usedCredits)),
    totalCount: Math.max(0, Math.round(totalCredits)),
    updatedAtMs: nowMs,
  };
}

function expiryMs(account: AccountData): number {
  if (account.accessExpiresAtMs !== null) return account.accessExpiresAtMs;
  const claims = decodeJwtPayload(account.accessToken);
  const expiresAt = number(claims?.exp);
  return expiresAt != null ? expiresAt * 1000 : Number.MAX_SAFE_INTEGER;
}

export function accountExpiring(
  data: AccountData,
  nowMs = Date.now(),
): boolean {
  return expiryMs(data) <= nowMs + ACCESS_REFRESH_SKEW_MS;
}

export function presentAccount(resource: ResourceSnapshot): ResourceView {
  const data = accountData(resource);
  const metrics: ResourceMetric[] = [];
  if (data.credit) {
    if (data.credit.usedCount !== null) {
      metrics.push({
        id: "credits-used",
        label: { "en-US": "Credits used", "zh-CN": "已用积分" },
        unit: "count",
        value: data.credit.usedCount,
      });
    }
    if (data.credit.remainingCount !== null) {
      metrics.push({
        id: "credits-remaining",
        label: { "en-US": "Credits remaining", "zh-CN": "剩余积分" },
        unit: "count",
        value: data.credit.remainingCount,
      });
    }
  }
  return {
    displayName: data.displayName ?? data.userId ?? "Trae CN account",
    ...(data.planType ? { tier: data.planType } : {}),
    ...(metrics.length > 0 ? { metrics } : {}),
  };
}

export async function refreshAccessToken(
  data: AccountData,
  context: PluginContext,
): Promise<AccountData | null> {
  if (!data.refreshToken) return null;
  if (
    data.refreshExpiresAtMs !== null && data.refreshExpiresAtMs <= Date.now()
  ) return null;
  const response = await context.network.fetch(EXCHANGE_TOKEN_URL, {
    method: "POST",
    headers: { accept: "application/json", "content-type": "application/json" },
    body: JSON.stringify({
      ClientID: CLIENT_ID,
      RefreshToken: data.refreshToken,
      ClientSecret: "-",
      UserID: data.userId ?? "",
    }),
  });
  const body = parseJsonObject(response.body);
  const result = object(body.Result ?? body.result) ?? body;
  const accessToken = text(result.Token ?? result.token);
  if (isSuccess(response.status) && accessToken) {
    const info = parseJsonObject(
      text(result.UserInfo ?? result.userInfo) ?? "",
    );
    return {
      ...data,
      accessToken,
      refreshToken: text(result.RefreshToken ?? result.refreshToken) ??
        data.refreshToken,
      userId: text(info.UserID ?? info.userId) ?? data.userId,
      displayName: text(info.ScreenName ?? info.screenName) ?? data.displayName,
      accessExpiresAtMs: timestampMs(result.TokenExpireAt ?? result.tokenExpireAt) ??
        data.accessExpiresAtMs,
      refreshExpiresAtMs: timestampMs(result.RefreshExpireAt ?? result.refreshExpireAt) ??
        data.refreshExpiresAtMs,
    };
  }
  if ([400, 401, 403].includes(response.status)) return null;
  const error = object(object(body.ResponseMetadata)?.Error);
  const message = text(error?.Message ?? error?.Code ?? body.message ?? body.error) ??
    response.body.slice(0, 500);
  throw new Error(
    `Trae token refresh failed (HTTP ${response.status}): ${message}`,
  );
}

/** 合并同一已存账号的并发令牌轮换。 */
const ACCOUNT_CACHE_SIZE = 128;
const latestAccounts = new Map<string, AccountData>();
const pendingRefreshes = new Map<string, Promise<AccountData | null>>();

export function latestAccountData(
  resourceId: string,
  data: AccountData,
): AccountData {
  const cached = latestAccounts.get(resourceId);
  if (
    cached && cached.machineId === data.machineId &&
    cached.deviceId === data.deviceId &&
    expiryMs(cached) >= expiryMs(data)
  ) return cached;
  latestAccounts.delete(resourceId);
  latestAccounts.set(resourceId, data);
  if (latestAccounts.size > ACCOUNT_CACHE_SIZE) {
    const oldest = latestAccounts.keys().next().value;
    if (oldest !== undefined) latestAccounts.delete(oldest);
  }
  return data;
}

export function sharedRefreshAccessToken(
  resourceId: string,
  data: AccountData,
  context: PluginContext,
): Promise<AccountData | null> {
  const current = latestAccountData(resourceId, data);
  if (!current.refreshToken) return Promise.resolve(null);
  if (
    current.refreshExpiresAtMs !== null &&
    current.refreshExpiresAtMs <= Date.now()
  ) {
    return Promise.resolve(null);
  }
  const key = `${resourceId}\u0000${current.refreshToken}`;
  const pending = pendingRefreshes.get(key);
  if (pending) return pending;
  const promise = refreshAccessToken(current, context)
    .then((next) => {
      if (next !== null) {
        latestAccounts.delete(resourceId);
        latestAccounts.set(resourceId, next);
      }
      return next;
    })
    .finally(() => pendingRefreshes.delete(key));
  pendingRefreshes.set(key, promise);
  return promise;
}

type PayResult = {
  status: number;
  body: Record<string, unknown>;
};

async function postPay(
  path: string,
  body: string,
  data: AccountData,
  context: PluginContext,
): Promise<PayResult> {
  const response = await context.network.fetch(`${PAY_BASE_URL}${path}`, {
    method: "POST",
    headers: accountHeaders(data),
    body,
  });
  return { status: response.status, body: parseJsonObject(response.body) };
}

function authRejected(status: number): boolean {
  return status === 401 || status === 403;
}

/**
 * 只读拉取档位与积分。401/403 表示凭证失效;网络或 5xx 失败保留旧展示数据,
 * 不能让一次积分查询失败覆盖已经轮换成功的令牌。
 */
export async function fetchAccountUsage(
  data: AccountData,
  context: PluginContext,
): Promise<AccountData | null> {
  try {
    const pay = await postPay(PAY_STATUS_PATH, "{}", data, context);
    if (authRejected(pay.status)) return null;
    const usage = await postPay(
      ENT_USAGE_PATH,
      '{"require_usage":true}',
      data,
      context,
    );
    if (authRejected(usage.status)) return null;
    const planType = (isSuccess(pay.status) ? parsePlanType(pay.body) : null) ??
      (isSuccess(usage.status) ? planFromPacks(usage.body) : null) ??
      data.planType;
    const credit = isSuccess(usage.status)
      ? parseCreditUsage(usage.body) ?? data.credit
      : data.credit;
    return { ...data, planType, credit };
  } catch {
    return data;
  }
}

/** 刷新凭证,再尽力更新账户档位与积分供展示。 */
export async function refreshAccount(
  resource: ResourceSnapshot,
  context: PluginContext,
): Promise<ResourcePatch> {
  let data = latestAccountData(resource.id, accountData(resource));
  if (accountExpiring(data)) {
    const refreshed = await sharedRefreshAccessToken(
      resource.id,
      data,
      context,
    );
    if (!refreshed) {
      return { state: { status: "invalid", message: EXPIRED_MESSAGE } };
    }
    data = refreshed;
  }
  const updated = await fetchAccountUsage(data, context);
  if (!updated) {
    return {
      privateData: accountPrivateData(data),
      state: { status: "invalid", message: EXPIRED_MESSAGE },
    };
  }
  return {
    privateData: accountPrivateData(updated),
    state: { status: "ready" },
  };
}

export type TraeErrorKind = "authentication" | "quota" | "rate-limit";

export function stateForError(
  kind: TraeErrorKind,
  retryAfterMs: number | null = null,
): ResourceState {
  if (kind === "authentication") {
    return { status: "invalid", message: EXPIRED_MESSAGE };
  }
  const delay = retryAfterMs ?? 60_000;
  const message = kind === "quota" ? "Trae quota is exhausted" : "Trae is rate-limited";
  return {
    status: "cooling",
    retryAtMs: Date.now() + Math.max(0, delay),
    message,
  };
}

function deviceType(): string {
  if (Deno.build.os === "darwin") return "mac";
  if (Deno.build.os === "windows") return "windows";
  return "linux";
}

/**
 * CN 网关头。机器/设备 ID 来自已存账号,绝不在每次请求里随机;
 * 只有 request/trace id 每次新生成。
 */
export function accountHeaders(
  account: AccountData,
  accept = "application/json",
): Record<string, string> {
  const requestId = crypto.randomUUID();
  const traceId = requestId.replaceAll("-", "");
  return {
    "authorization": `Cloud-IDE-JWT ${account.accessToken}`,
    "x-ide-token": account.accessToken,
    "x-cloudide-token": account.accessToken,
    ...(account.userId ? { "x-uid": account.userId } : {}),
    "x-app-id": APP_ID,
    "x-machine-id": account.machineId,
    "x-device-id": account.deviceId,
    "x-device-type": deviceType(),
    "x-app-version": APP_VERSION,
    "x-ide-version": APP_VERSION,
    "x-app-version-code": VERSION_CODE,
    "x-ide-version-code": VERSION_CODE,
    "x-ide-version-type": "stable",
    "request-traffic-type": "prod",
    "content-type": "application/json",
    "accept": accept,
    "user-agent": `Trae/${APP_VERSION}`,
    "x-request-id": requestId,
    "x-trae-request-id": requestId,
    "x-custom-trace-id": traceId,
    "x-flow-traceparent": `04-${traceId}-${traceId.slice(0, 16)}-01`,
  };
}
