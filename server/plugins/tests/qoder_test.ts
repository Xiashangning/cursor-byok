import type { JsonValue } from "cursor-byok:plugin";
import { fileURLToPath } from "node:url";
import type {
  NetworkEventStream,
  NetworkRequestInit,
  NetworkResponse,
  PluginContext,
} from "cursor-byok:plugin";
import type { ModelEvent, ProviderInvokeInput } from "cursor-byok:provider";
import type { ResourceSnapshot } from "cursor-byok:resource";
import {
  assert,
  assertEquals,
  context,
  request,
  response,
  snapshot,
  sse,
  streamResponse,
} from "./helpers.ts";
import {
  isAuthenticationError,
  isQueuedError,
  isQuotaError,
  QoderChatError,
  streamQoderChat,
} from "../build-in/qoder-auth/stream.ts";
import { buildRequestBody, requestIdentity } from "../build-in/qoder-auth/request.ts";
import { parseCatalog } from "../build-in/qoder-auth/models.ts";
import { qoderDeviceOAuth } from "../build-in/qoder-auth/oauth.ts";
import { qoderProvider } from "../build-in/qoder-auth/provider.ts";
import {
  accountData,
  credentialImport,
  latestAccountData,
  parseQuotaUsage,
  planTierLabel,
  presentAccount,
  quotaState,
  readTokenBundle,
  refreshAccount,
  RESOURCE_TYPE,
  sharedRefreshAccessToken,
} from "../build-in/qoder-auth/resources.ts";
import {
  aesCbcEncrypt,
  jsonSortedCompact,
  machineIdentity,
  md5Hex,
  qoderDecode,
  qoderEncode,
  rsaPkcs1v15Encrypt,
} from "../build-in/qoder-auth/sign.ts";

/** 自增 id 是负载:latestAccountData 以资源 id 为键,共享缓存的用例不能撞车。 */
const qoderSnapshot = (privateData: JsonValue, id: string) =>
  snapshot(RESOURCE_TYPE, "qoder:user-1", privateData, id);

function account(overrides: Record<string, JsonValue> = {}): JsonValue {
  return {
    security_oauth_token: "access-old",
    refresh_token: "refresh-old",
    user_id: "user-1",
    user_name: "Qoder User",
    machine_id: "11111111-1111-4111-8111-111111111111",
    access_expires_at_ms: null,
    refresh_token_expires_at_ms: null,
    profile: {
      id: "user-1",
      name: "Ada",
      email: "ada@example.com",
      organizationId: "org-1",
      organizationName: "Example Org",
      organizationTags: ["team"],
      userType: null,
      dataPolicyAgreed: false,
    },
    quota: null,
    user_type: "teams",
    ...overrides,
  };
}

function envelope(body: unknown, statusCodeValue = 200): string {
  return `data:${
    JSON.stringify({
      headers: { "Content-Type": ["application/json"] },
      body: typeof body === "string" ? body : JSON.stringify(body),
      statusCodeValue,
      statusCode: statusCodeValue === 200 ? "OK" : "ERROR",
    })
  }`;
}

function chunk(value: unknown): string {
  return envelope({
    choices: [{ index: 0, delta: value as Record<string, JsonValue> }],
    created: 1,
    id: "chatcmpl-1",
    model: "auto",
    object: "chat.completion.chunk",
  });
}

function invokeInput(
  resource: ResourceSnapshot | null = qoderSnapshot(account(), "qoder-invoke"),
): ProviderInvokeInput {
  return {
    model: {
      id: "qmodel_38max",
      displayName: "Qwen3.8-Max",
      capabilities: { images: true },
      privateData: { key: "qmodel_38max", is_vl: true, is_reasoning: true },
    },
    resource,
    request: request(32_000),
  };
}

async function collect(
  input: ProviderInvokeInput,
  lines: string[],
  status = 200,
): Promise<ModelEvent[]> {
  const events: ModelEvent[] = [];
  await streamQoderChat(
    {
      model: input.model,
      request: input.request,
      data: accountData(input.resource!),
    },
    { emit: (event) => void events.push(event) },
    context({ stream: () => streamResponse(lines, status) }),
  );
  return events;
}

type NetworkCall = {
  kind: "fetch" | "stream";
  url: string;
  init: NetworkRequestInit | undefined;
};

/** 记录精确的 SDK init,直接断言 purpose 契约而不是推断。 */
function recordingContext(
  handlers: {
    fetch?: (
      url: string,
      init?: NetworkRequestInit,
    ) => NetworkResponse | Promise<NetworkResponse>;
    stream?: (
      url: string,
      init?: NetworkRequestInit,
    ) => NetworkEventStream | Promise<NetworkEventStream>;
  },
): { context: PluginContext; calls: NetworkCall[] } {
  const calls: NetworkCall[] = [];
  return {
    context: {
      network: {
        fetch: async (url, init) => {
          calls.push({ kind: "fetch", url, init });
          if (!handlers.fetch) throw new Error("unexpected Qoder fetch");
          return await handlers.fetch(url, init);
        },
        stream: async (url, init) => {
          calls.push({ kind: "stream", url, init });
          if (!handlers.stream) throw new Error("unexpected Qoder stream");
          return await handlers.stream(url, init);
        },
      },
      signal: new AbortController().signal,
    },
    calls,
  };
}

/** 原始凭证只用于布尔判断,失败信息不会打印它们。 */
const RAW_CREDENTIALS = [
  "access-old",
  "refresh-old",
  "access-new",
  "refresh-new",
];

function containsRawCredentialText(value: string): boolean {
  return RAW_CREDENTIALS.some((secret) => value.includes(secret));
}

function assertNoRawCredentials(call: NetworkCall): void {
  assert(
    !containsRawCredentialText(
      `${call.url}\n${JSON.stringify(call.init ?? {})}`,
    ),
    "model-tagged Qoder request must not contain raw access or refresh credentials",
  );
  const body = call.init?.body;
  assert(typeof body === "string", "model request must carry an encoded body");
  const decoded = new TextDecoder().decode(qoderDecode(body));
  assert(
    !containsRawCredentialText(decoded),
    "decoded Qoder model body must not contain raw access or refresh credentials",
  );
  const parsed = JSON.parse(decoded) as Record<string, JsonValue>;
  assert(
    parsed.stream === true,
    "decoded Qoder model body must declare stream mode",
  );
  assert(
    Array.isArray(parsed.messages),
    "decoded Qoder model body must carry messages",
  );
}

// OAuth

Deno.test("设备授权生成 PKCE S256 登录 URL,poll 处理 pending、缺 token 与别名响应", async () => {
  const before = Date.now();
  const begun = await qoderDeviceOAuth.begin(context({}));
  const after = Date.now();
  const session = begun.session as Record<string, string>;
  const url = new URL(begun.verificationUrl);

  assert(session.verifier.length >= 43 && session.verifier.length <= 128);
  assert(/^[A-Za-z0-9._~-]+$/.test(session.verifier));
  assertEquals(
    url.origin + url.pathname,
    "https://qoder.com/device/selectAccounts",
  );
  assertEquals(url.searchParams.get("challenge_method"), "S256");
  assertEquals(url.searchParams.get("nonce"), session.nonce);
  assertEquals(url.searchParams.get("machine_id"), session.machineId);
  assertEquals(
    url.searchParams.get("client_id"),
    "e883ade2-e6e3-4d6d-adf7-f92ceff5fdcb",
  );
  assertEquals(begun.pollIntervalMs, 1_000);
  assert(
    begun.expiresAtMs >= before + 300_000 &&
      begun.expiresAtMs <= after + 300_000,
  );

  const pending = await qoderDeviceOAuth.poll(
    session,
    context({
      fetch: (pollUrl, init) => {
        const parsed = new URL(pollUrl);
        assertEquals(
          parsed.origin + parsed.pathname,
          "https://openapi.qoder.sh/api/v1/deviceToken/poll",
        );
        assertEquals(parsed.searchParams.get("verifier"), session.verifier);
        assertEquals(init?.headers?.accept, "application/json");
        return response("", 404);
      },
    }),
  );
  assertEquals(pending, { status: "pending" });

  const failed = await qoderDeviceOAuth.poll(
    session,
    context({ fetch: () => response({ user_id: "user-1" }) }),
  );
  assertEquals(failed, {
    status: "failed",
    message: "Qoder device authorization response is missing a token",
  });

  const now = Date.now();
  const refreshExpirySeconds = Math.floor(now / 1000) + 86_400;
  const completed = await qoderDeviceOAuth.poll(
    session,
    context({
      fetch: () =>
        response({
          token: "security-token",
          refreshToken: "refresh-token",
          uid: "user-oauth",
          userName: "OAuth User",
          expiresIn: 3_600,
          refresh_token_expires_at: refreshExpirySeconds,
        }),
    }),
  );
  assert(completed.status === "completed");
  const data = completed.resources[0].privateData as Record<string, JsonValue>;
  assertEquals(completed.resources[0].key, "qoder:user-oauth");
  assertEquals(data.security_oauth_token, "security-token");
  assertEquals(data.refresh_token, "refresh-token");
  assertEquals(data.user_id, "user-oauth");
  assertEquals(data.user_name, "OAuth User");
  assertEquals(data.machine_id, session.machineId);
  const accessExpiry = data.access_expires_at_ms as number;
  assert(
    accessExpiry >= now + 3_599_000 && accessExpiry <= Date.now() + 3_601_000,
  );
  assertEquals(data.refresh_token_expires_at_ms, refreshExpirySeconds * 1000);
});

// Import

Deno.test("批量导出格式导入账号,坏文件与坏条目只告警", async () => {
  const imported = await credentialImport.parse([
    {
      name: "qoder.json",
      content: JSON.stringify({
        accounts: [account(), account({ security_oauth_token: "" }), 42],
      }),
    },
    { name: "broken.json", content: "{not json" },
  ], context({}));

  assertEquals(imported.resources, [{
    key: "qoder:user-1",
    privateData: account(),
  }]);
  assertEquals(imported.warnings, [
    "qoder.json: account 2 is invalid: Qoder account resource is missing its access token",
    "qoder.json: account 3 is not an object",
    "broken.json: not valid JSON",
  ]);

  const failure = await credentialImport.parse(
    [{ name: "empty.json", content: "{}" }],
    context({}),
  ).then(() => null, (cause: unknown) => cause);
  assert(failure instanceof Error);
  assertEquals(failure.message, "empty.json: missing accounts array");
});

// Resources

Deno.test("latestAccountData 在同资源换凭证或账号时丢弃旧缓存", () => {
  const replacements: Record<string, JsonValue>[] = [
    { security_oauth_token: "access-new" },
    { refresh_token: "refresh-new" },
    { user_id: "user-2" },
    { machine_id: "machine-new" },
  ];
  for (const [index, replacement] of replacements.entries()) {
    const id = `qoder-cache-replacement-${index}`;
    const original = accountData(qoderSnapshot(
      account({ machine_id: "" }),
      id,
    ));
    assertEquals(latestAccountData(id, original), original);

    const changed = accountData(qoderSnapshot(
      account({ machine_id: "", ...replacement }),
      id,
    ));
    assertEquals(latestAccountData(id, changed), changed);
  }
});

Deno.test("access-only 账号后台刷新不轮换,凭证拒绝标记失效", async () => {
  const calls: string[] = [];
  const patch = await refreshAccount(
    qoderSnapshot(
      account({ refresh_token: null }),
      "qoder-access-only-refresh",
    ),
    context({
      fetch: (url, init) => {
        calls.push(url);
        assert(!url.endsWith("/deviceToken/refresh"));
        assertEquals(init?.headers?.authorization, "Bearer access-old");
        if (url.endsWith("/userinfo")) {
          return response({ id: "user-1", name: "Ada" });
        }
        if (url.endsWith("/user/status")) {
          return response({ userType: "teams", quota: 10 });
        }
        return response({
          totalUsagePercentage: 25,
          userQuota: { total: 100, used: 25, remaining: 75 },
        });
      },
    }),
  );
  assertEquals(patch.state, { status: "ready" });
  assert(
    patch.privateData !== null && typeof patch.privateData === "object" &&
      !Array.isArray(patch.privateData),
  );
  assertEquals(patch.privateData.security_oauth_token, "access-old");
  assertEquals(patch.privateData.refresh_token, null);
  assertEquals(calls, [
    "https://openapi.qoder.sh/api/v1/userinfo",
    "https://openapi.qoder.sh/api/v3/user/status",
    "https://openapi.qoder.sh/api/v2/quota/usage",
  ]);

  const rejected = await refreshAccount(
    qoderSnapshot(
      account({ refresh_token: null }),
      "qoder-access-only-rejected",
    ),
    context({ fetch: () => response("denied", 401) }),
  );
  assertEquals(rejected.state, {
    status: "invalid",
    message: "Qoder authorization expired; sign in again",
  });
});

Deno.test("refreshAccount 未临期不轮换令牌,仍刷新用户信息与额度", async () => {
  const calls: string[] = [];
  const patch = await refreshAccount(
    qoderSnapshot(
      account({ access_expires_at_ms: Date.now() + 30 * 60 * 1000 }),
      "qoder-refresh-not-expiring",
    ),
    context({
      fetch: (url, init) => {
        calls.push(url);
        assert(!url.endsWith("/deviceToken/refresh"));
        assertEquals(init?.headers?.authorization, "Bearer access-old");
        if (url.endsWith("/userinfo")) {
          return response({ id: "user-1", name: "Ada" });
        }
        if (url.endsWith("/user/status")) {
          return response({ userType: "teams", quota: 10 });
        }
        assertEquals(url, "https://openapi.qoder.sh/api/v2/quota/usage");
        return response({
          totalUsagePercentage: 25,
          userQuota: { total: 100, used: 25, remaining: 75 },
        });
      },
    }),
  );
  assertEquals(calls, [
    "https://openapi.qoder.sh/api/v1/userinfo",
    "https://openapi.qoder.sh/api/v3/user/status",
    "https://openapi.qoder.sh/api/v2/quota/usage",
  ]);
  assertEquals(patch.state, { status: "ready" });
  const data = patch.privateData as Record<string, JsonValue>;
  assertEquals(data.security_oauth_token, "access-old");
  assertEquals(data.refresh_token, "refresh-old");
});

Deno.test("本地 refresh 过期时间不得阻止服务端刷新,成功则保持账户有效", async () => {
  const now = Date.now();
  const calls: string[] = [];
  const patch = await refreshAccount(
    qoderSnapshot(
      account({
        access_expires_at_ms: now - 8 * 60 * 60 * 1000,
        refresh_token_expires_at_ms: now - 1,
      }),
      "qoder-local-refresh-expiry-not-authoritative",
    ),
    context({
      fetch: (url, init) => {
        calls.push(url);
        assertEquals(url, "https://openapi.qoder.sh/api/v1/deviceToken/refresh");
        assertEquals(JSON.parse(init?.body ?? "{}"), {
          refresh_token: "refresh-old",
          machine_id: "11111111-1111-4111-8111-111111111111",
        });
        return response({
          deviceToken: "access-new",
          refreshToken: "refresh-new",
          expires_in: 86_400_000,
          refresh_expires_at: new Date(now + 172_800_000).toISOString(),
        });
      },
    }),
  );

  // 一次性轮换的凭证必须先交给宿主持久化,不能等待 auxiliary 请求。
  assertEquals(calls, ["https://openapi.qoder.sh/api/v1/deviceToken/refresh"]);
  assertEquals(patch.state, { status: "ready" });
  const data = patch.privateData as Record<string, JsonValue>;
  assertEquals(data.security_oauth_token, "access-new");
  assertEquals(data.refresh_token, "refresh-new");
  assertEquals(data.refresh_token_expires_at_ms, now + 172_800_000);
});

Deno.test("后台 access token 被拒时先刷新恢复,不直接要求重新登录", async () => {
  const calls: string[] = [];
  const patch = await refreshAccount(
    qoderSnapshot(
      account({ access_expires_at_ms: Date.now() + 30 * 60 * 1000 }),
      "qoder-background-401-refresh",
    ),
    context({
      fetch: (url) => {
        calls.push(url);
        if (url.endsWith("/userinfo")) return response("stale access token", 401);
        assertEquals(url, "https://openapi.qoder.sh/api/v1/deviceToken/refresh");
        return response({
          device_token: "access-new",
          refresh_token: "refresh-new",
          expires_in: 86_400_000,
        });
      },
    }),
  );

  assertEquals(calls, [
    "https://openapi.qoder.sh/api/v1/userinfo",
    "https://openapi.qoder.sh/api/v1/deviceToken/refresh",
  ]);
  assertEquals(patch.state, { status: "ready" });
  const data = patch.privateData as Record<string, JsonValue>;
  assertEquals(data.security_oauth_token, "access-new");
  assertEquals(data.refresh_token, "refresh-new");
});

Deno.test("后台收到离线会话拒绝时明确标记失效,不作为暂态网络错误抛出", async () => {
  const patch = await refreshAccount(
    qoderSnapshot(
      account({ access_expires_at_ms: Date.now() - 1 }),
      "qoder-refresh-offline-session",
    ),
    context({
      fetch: () => response({ code: 12153, message: "Offline user session not found" }, 403),
    }),
  );
  assertEquals(patch.state, {
    status: "invalid",
    message: "Qoder authorization expired; sign in again",
  });
});

Deno.test("无明确凭证错误 bodyless 403 是暂态失败,不标记账户失效", async () => {
  let caught: unknown = null;
  try {
    await refreshAccount(
      qoderSnapshot(
        account({ access_expires_at_ms: Date.now() - 1 }),
        "qoder-refresh-bodyless-403",
      ),
      context({ fetch: () => response("", 403) }),
    );
  } catch (error) {
    caught = error;
  }
  assert(caught instanceof Error);
  assert(caught.message.includes("HTTP 403"));
});

Deno.test("readTokenBundle 按 30 天阈值区分相对过期时间的秒与毫秒", () => {
  const now = Date.now();
  const seconds = readTokenBundle({
    device_token: "a",
    expires_in: 3_600,
    refresh_token_expires_in: 86_400,
  }, now);
  assertEquals(seconds?.accessExpiresAtMs, now + 3_600_000);
  assertEquals(seconds?.refreshExpiresAtMs, now + 86_400_000);

  const millis = readTokenBundle({
    device_token: "b",
    expires_in: 86_400_000,
    refresh_token_expires_in: 172_800_000,
  }, now);
  assertEquals(millis?.accessExpiresAtMs, now + 86_400_000);
  assertEquals(millis?.refreshExpiresAtMs, now + 172_800_000);

  const camelCase = readTokenBundle({
    accessToken: "c",
    refreshToken: "r",
    expiresIn: 3_600,
    refreshExpiresAt: "2030-01-01T00:00:00Z",
  }, now);
  assertEquals(camelCase?.accessToken, "c");
  assertEquals(camelCase?.refreshToken, "r");
  assertEquals(camelCase?.accessExpiresAtMs, now + 3_600_000);
  assertEquals(
    camelCase?.refreshExpiresAtMs,
    Date.parse("2030-01-01T00:00:00Z"),
  );
});

Deno.test("资源刷新归一滴令牌、轮换、缓存资料与积分额度,并映射耗尽/拒绝状态", async () => {
  const bundle = readTokenBundle({
    device_token: "dt-1",
    refresh_token: "drt-1",
    user_id: "user-1",
    expires_at: "2030-01-01T00:00:00Z",
    refresh_token_expires_in: 86_400,
  });
  assert(bundle !== null);
  assertEquals(bundle.accessToken, "dt-1");
  assertEquals(bundle.refreshToken, "drt-1");
  assertEquals(bundle.userId, "user-1");
  assertEquals(bundle.accessExpiresAtMs, Date.parse("2030-01-01T00:00:00Z"));
  assertEquals(readTokenBundle({ user_id: "user-1" }), null);

  let call = 0;
  const resource = qoderSnapshot(
    account({ access_expires_at_ms: Date.now() + 5 * 60 * 1000 }),
    "qoder-refresh",
  );
  const fetch = (url: string, init?: NetworkRequestInit): NetworkResponse => {
    call += 1;
    assertEquals(
      init?.headers?.authorization,
      call === 1 ? undefined : "Bearer access-new",
    );
    if (call === 1) {
      assertEquals(url, "https://openapi.qoder.sh/api/v1/deviceToken/refresh");
      return response({
        device_token: "access-new",
        refresh_token: "refresh-new",
        expires_in: 3_600,
        refresh_token_expires_in: 3_600,
      });
    }
    if (call === 2) {
      assertEquals(url, "https://openapi.qoder.sh/api/v1/userinfo");
      return response({
        id: "user-1",
        name: "Ada",
        email: "ada@example.com",
        organization_id: "org-1",
        organization_name: "Example Org",
      });
    }
    if (call === 3) {
      assertEquals(url, "https://openapi.qoder.sh/api/v3/user/status");
      return response({
        userType: "teams",
        plan: "PLAN_TIER_TEAM",
        userTag: "Teams",
        isQuotaExceeded: false,
        quota: 0,
        nextResetAt: 1_792_753_794_979,
      });
    }
    assertEquals(url, "https://openapi.qoder.sh/api/v2/quota/usage");
    return response({
      usageType: "credits",
      totalUsagePercentage: 0.25,
      isQuotaExceeded: false,
      expiresAt: 1_792_753_794_979,
      userQuota: {
        total: 3_000,
        used: 7.5,
        remaining: 2_992.5,
        percentage: 0.25,
        unit: "credits",
      },
      orgResourcePackage: {
        used: 170,
        remaining: 236_987,
        unit: "credits",
        cap: -1,
        available: true,
      },
    });
  };
  const rotated = await refreshAccount(resource, context({ fetch }));
  assertEquals(rotated.state, { status: "ready" });
  assertEquals(call, 1);

  const patch = await refreshAccount(
    { ...resource, privateData: rotated.privateData! },
    context({ fetch }),
  );

  const data = accountData({
    ...qoderSnapshot(account(), "qoder-refresh"),
    ...patch,
    privateData: patch.privateData!,
  });
  assertEquals(data.accessToken, "access-new");
  assertEquals(data.refreshToken, "refresh-new");
  assertEquals(data.userType, "teams");
  assertEquals(data.quota?.planLabel, "PLAN_TIER_TEAM");
  assertEquals(data.quota?.remainingPercent, 99.75);
  // Teams 池化账号:剩余=个人(2992.5)+团队池(236987),已用=个人(7.5)+团队池(170)。
  assertEquals(data.quota?.pooled, true);
  assertEquals(data.quota?.remainingCount, 239_979.5);
  assertEquals(data.quota?.usedCount, 177.5);
  assertEquals(data.quota?.exceeded, false);
  assertEquals(patch.state, { status: "ready" });
  assertEquals(call, 4);

  const quota = parseQuotaUsage({
    totalUsagePercentage: 100,
    isQuotaExceeded: true,
    expiresAt: Date.now() + 3_600_000,
    userQuota: { remaining: 0 },
  });
  assertEquals(quota.remainingPercent, 0);
  assertEquals(quota.remainingCount, 0);
  assertEquals(quota.exceeded, true);
  assert(quota.resetAtMs !== null && quota.resetAtMs > Date.now());
  assertEquals(quotaState(quota).status, "cooling");

  const rejected = await refreshAccount(
    qoderSnapshot(
      account({ access_expires_at_ms: Date.now() - 1 }),
      "qoder-refresh-rejected",
    ),
    context({
      fetch: () =>
        response(
          {
            errorCode: "DeviceRefreshTokenPrefixInvalid",
            errorMessage: "invalid refresh_token: must start with drt-",
          },
          400,
        ),
    }),
  );
  assertEquals(rejected, {
    state: {
      status: "invalid",
      message: "Qoder authorization expired; sign in again",
    },
  });
});

function quotaView(overrides: Record<string, JsonValue> = {}): JsonValue {
  return {
    planLabel: "PLAN_TIER_TEAM",
    userTag: null,
    remainingPercent: null,
    remainingCount: null,
    exceeded: false,
    resetAtMs: null,
    updatedAtMs: 1,
    ...overrides,
  };
}

Deno.test("presentAccount 投影资料与积分,池化账号拆分已用/剩余", () => {
  const view = presentAccount(qoderSnapshot(
    account({
      quota: quotaView({
        userTag: "Teams",
        remainingCount: 2_993,
        totalCount: 5_000,
      }),
    }),
    "qoder-view-count",
  ));
  assertEquals(view.displayName, "Ada");
  assertEquals(view.tier, "TEAMS");
  assertEquals(view.metrics?.[0].id, "quota-count");
  assertEquals(view.metrics?.[0].value, 2_993);
  assertEquals(view.metrics?.[0].total, 5_000);

  // 没有 userTag 时把 plan 枚举人性化后做徽章。
  assertEquals(planTierLabel("PLAN_TIER_TEAM"), "Team");
  assertEquals(planTierLabel("PLAN_TIER_PERSONAL_PRO"), "Personal Pro");
  assertEquals(planTierLabel(null), null);
  const fallback = presentAccount(qoderSnapshot(
    account({
      quota: quotaView({
        planLabel: "PLAN_TIER_ENTERPRISE",
        remainingPercent: 80,
      }),
    }),
    "qoder-view-percent",
  ));
  assertEquals(fallback.tier, "ENTERPRISE");
  assertEquals(fallback.metrics?.[0].id, "quota-percent");
  assertEquals(fallback.metrics?.[0].value, 80);

  const pooledView = presentAccount(qoderSnapshot(
    account({
      quota: quotaView({
        userTag: "Teams",
        pooled: true,
        usedCount: 6_088,
        remainingCount: 211_426,
        resetAtMs: 1_792_753_794_979,
      }),
    }),
    "qoder-view-pooled",
  ));
  assertEquals(pooledView.tier, "TEAMS");
  assertEquals(pooledView.metrics?.map((metric) => metric.id), [
    "quota-used",
    "quota-remaining",
  ]);
  assertEquals(pooledView.metrics?.[0].value, 6_088);
  assertEquals(pooledView.metrics?.[1].value, 211_426);
});

Deno.test("parseQuotaUsage 对池化账号合计个人与团队池", () => {
  // cap = -1(无上限):团队池剩余用 remaining。
  const pooled = parseQuotaUsage({
    totalUsagePercentage: 1,
    isQuotaExceeded: false,
    userQuota: { total: 3_000, used: 3_000, remaining: 0, percentage: 100 },
    orgResourcePackage: {
      used: 3_088,
      remaining: 211_426,
      cap: -1,
      available: true,
    },
  });
  assertEquals(pooled.pooled, true);
  assertEquals(pooled.usedCount, 6_088);
  assertEquals(pooled.remainingCount, 211_426);

  // cap != -1(有上限):团队池剩余用 cap 而不是 remaining。
  const capped = parseQuotaUsage({
    totalUsagePercentage: 5,
    isQuotaExceeded: false,
    userQuota: { total: 3_000, used: 100, remaining: 2_900 },
    orgResourcePackage: {
      used: 500,
      remaining: 999_999,
      cap: 50_000,
      available: true,
    },
  });
  assertEquals(capped.pooled, true);
  assertEquals(capped.usedCount, 600);
  assertEquals(capped.remainingCount, 2_900 + 50_000);

  // org.available = false 时回退个人口径。
  const notPooled = parseQuotaUsage({
    totalUsagePercentage: 20,
    isQuotaExceeded: false,
    userQuota: { total: 3_000, used: 600, remaining: 2_400 },
    orgResourcePackage: { used: 1, remaining: 1, cap: -1, available: false },
  });
  assertEquals(notPooled.pooled, false);
  assertEquals(notPooled.usedCount, 600);
  assertEquals(notPooled.remainingCount, 2_400);
});

// Signing

const vectors = {
  encode_empty_object: "$kwm",
  encode_json_hello: "&QPSWBEw$oK*BMn*QG(mYKiBMn%G",
  aes_key: "0123456789abcdef",
  aes_plain: "Hello, Qoder! 1234567890abcdef",
  aes_cipher_hex: "a909ce1a6f1e8384d5605e37c0a5b13c174787da2db09d07ddefd4b9e91c9520",
  rsa_plain: "0123456789abcdef",
  rsa_ps_hex:
    "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d",
  rsa_cipher_hex:
    "0a3df0703dc7572dd84ad3fd6ac2be99a534c5a789fb48be00916fcba8be437f55827b897b41a7a8953431aca2f97a4558263333b45308121f075f1cf6b2830fe3e42659f9547a1ffe4eca279ca6040b0237e01f0c5014903147ecc7333c37ea11fb67839ddbeca6d231870d8b59a485334d110abc7b962d3b01cddaf3ef8901",
  machine_id: "a453681e676d43b7f40915ed1fae05f3",
  machine_type: "c0276ea2a9b725cf6b",
  machine_token: "qMpLpigA0-itbtmk6lNdxSPxWBr2omQod6gWbAY5A-5",
  identity_plain:
    '{"aid":"019dbeaf-75e1-759b-af1a-989c0ec9d54f","name":"shangning xia","organization_id":"019dba08-3b9e-78a6-ba4c-b31dceb4a579","organization_name":"穹彻智能","refresh_token":"drt-probe","security_oauth_token":"dt-probe","uid":"019dbeaf-75e1-759b-af1a-989c0ec9d54f","user_type":"teams","yx_uid":""}',
};

function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join(
    "",
  );
}

Deno.test("签名原语匹配参考向量", async () => {
  assertEquals(qoderEncode("{}"), vectors.encode_empty_object);
  assertEquals(qoderEncode('{"a":1,"b":"你好"}'), vectors.encode_json_hello);
  assertEquals(
    new TextDecoder().decode(qoderDecode(vectors.encode_json_hello)),
    '{"a":1,"b":"你好"}',
  );

  assertEquals(md5Hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
  assertEquals(md5Hex(""), "d41d8cd98f00b204e9800998ecf8427e");
  const key = new TextEncoder().encode(vectors.aes_key);
  const sealed = await aesCbcEncrypt(
    new TextEncoder().encode(vectors.aes_plain),
    key,
  );
  assertEquals(hex(sealed), vectors.aes_cipher_hex);
  const padding = new Uint8Array(
    vectors.rsa_ps_hex.match(/.{2}/g)!.map((pair) => parseInt(pair, 16)),
  );
  const cipher = rsaPkcs1v15Encrypt(
    new TextEncoder().encode(vectors.rsa_plain),
    padding,
  );
  assertEquals(hex(cipher), vectors.rsa_cipher_hex);

  const identity = await machineIdentity(
    "019dbeaf-75e1-759b-af1a-989c0ec9d54f",
  );
  assertEquals(identity.machineId, vectors.machine_id);
  assertEquals(identity.machineType, vectors.machine_type);
  assertEquals(identity.machineToken, vectors.machine_token);

  assertEquals(
    jsonSortedCompact({
      name: "shangning xia",
      aid: "019dbeaf-75e1-759b-af1a-989c0ec9d54f",
      uid: "019dbeaf-75e1-759b-af1a-989c0ec9d54f",
      yx_uid: "",
      organization_id: "019dba08-3b9e-78a6-ba4c-b31dceb4a579",
      organization_name: "穹彻智能",
      user_type: "teams",
      security_oauth_token: "dt-probe",
      refresh_token: "drt-probe",
    }),
    vectors.identity_plain,
  );
  assertEquals(jsonSortedCompact({ b: "2", a: "1" }), '{"a":"1","b":"2"}');
});

// Models

function versionBody(version: string, ossUrl: string): string {
  return JSON.stringify({
    success: true,
    data: { version, ossUrl, publishTime: "2026-09-20T02:51:01.212Z" },
  });
}

const textsBody = JSON.stringify({
  zh: {
    "modelSelector.item.auto": "自动",
    "modelSelector.item.auto.description": "智能选择最适合的模型",
    "modelSelector.item.kmodel": "Kimi-K2.8-Preview",
    "modelSelector.item.kmodel.functionSwitch.highspeed.description": "速度提升 6x",
    "modelSelector.item.qmodel_38max": "Qwen3.8-Max",
    "modelSelector.item.qmodel_38max.description": "千问最新一代大基座模型。",
    "modelSelector.item.qmodel_38max.markdownDescription": "千问最新一代大基座模型（markdown）。",
  },
  en: {
    "modelSelector.item.auto": "Auto",
    "modelSelector.item.en-only": "Only English",
    "modelSelector.item.en-only.description": "English fallback blurb",
  },
});

const catalogBody = JSON.stringify({
  chat: [
    {
      key: "auto",
      display_name: "Auto",
      enable: true,
      is_vl: true,
      is_reasoning: false,
      is_default: true,
    },
    {
      key: "qmodel_38max",
      display_name: "Qwen3.8-Max",
      enable: true,
      is_vl: true,
      is_reasoning: true,
      price_factor: 0.5,
      context_config: {
        "1M": { token_count: 1_000_000 },
        "200K": { token_count: 200_000, is_default: true },
        "400K": { token_count: 400_000 },
      },
      thinking_config: {
        enabled: {
          efforts: { xhigh: { is_default: true }, low: {}, medium: {} },
        },
      },
    },
    {
      key: "retired",
      display_name: "Retired",
      enable: false,
      is_vl: false,
      is_reasoning: false,
    },
  ],
});

Deno.test("模型目录跨网关回退,官方文案按版本缓存,notes 从快照派生", async () => {
  const ossUrl = "https://qoder-ide.oss-accelerate.aliyuncs.com/ide-text/qoder-ide/list.json";
  const urls: string[] = [];
  let authorization = "";
  const modelsContext = context({
    fetch: (url, init) => {
      urls.push(url);
      if (url.startsWith("https://api1.")) return response("boom", 500);
      if (url.startsWith("https://center.qoder.sh/")) {
        return response(versionBody("qoder-text-v1", ossUrl));
      }
      if (url.startsWith("https://qoder-ide.oss")) return response(textsBody);
      authorization = init?.headers?.authorization ?? "";
      assertEquals(init?.method, "GET");
      assertEquals(init?.headers?.accept, "application/json");
      assertEquals(init?.headers?.["cosy-clienttype"], "5");
      assertEquals(typeof init?.headers?.["cosy-machineid"], "string");
      assertEquals(init?.headers?.["X-IDE-Platform"], "qoder_cli");
      assertEquals(init?.headers?.["X-Version"], "1.1.97");
      assertEquals(init?.headers?.["X-Machine-OS"], Deno.build.os);
      assertEquals(typeof init?.headers?.["X-Machine-Id"], "string");
      assertEquals(init?.headers?.["user-agent"], undefined);
      return response(catalogBody);
    },
  });

  const definitions = await qoderProvider.models!.list(
    { resource: qoderSnapshot(account(), "qoder-models") },
    modelsContext,
  );
  assert(authorization.startsWith("Bearer COSY."));
  assertEquals(definitions.map((model) => model.id), ["auto", "qmodel_38max"]);
  assertEquals(definitions[0].displayName, "自动");
  assertEquals(definitions[0].description, "智能选择最适合的模型");
  assertEquals(definitions[1].displayName, "Qwen3.8-Max");
  assertEquals(
    definitions[1].description,
    "千问最新一代大基座模型（markdown）。",
  );
  assertEquals(definitions[1].capabilities?.images, true);
  assertEquals(definitions[1].effortOptions, ["low", "medium", "xhigh"]);
  assertEquals(definitions[1].contextOptions, ["200k", "400k", "1m"]);
  assertEquals(
    (definitions[1].privateData as Record<string, JsonValue>).key,
    "qmodel_38max",
  );
  assertEquals(urls.filter((url) => url.startsWith("https://api")), [
    "https://api1.qoder.sh/algo/api/v2/model/list?Encode=1",
    "https://api2.qoder.sh/algo/api/v2/model/list?Encode=1",
  ]);

  // 同一发布版本第二次列模型不再下载 OSS JSON。
  urls.length = 0;
  await qoderProvider.models!.list(
    { resource: qoderSnapshot(account(), "qoder-models-2") },
    modelsContext,
  );
  assertEquals(urls.filter((url) => url === ossUrl), []);
  assertEquals(
    urls.filter((url) => url.startsWith("https://center.qoder.sh/")),
    ["https://center.qoder.sh/ide-text/latest?namespace=qoder-ide"],
  );

  let error: unknown;
  try {
    await qoderProvider.models!.list({ resource: null }, modelsContext);
  } catch (caught) {
    error = caught;
  }
  assert(
    error instanceof Error &&
      error.message === "add a Qoder account before listing Qoder models",
    `null resource must be rejected with the account guidance, got ${String(error)}`,
  );

  // 文本服务失败时退回目录名,列表仍然成功。
  const noTexts = await qoderProvider.models!.list(
    { resource: qoderSnapshot(account(), "qoder-models-3") },
    context({
      fetch: (url) => {
        if (url.startsWith("https://center.qoder.sh/")) {
          return response("down", 503);
        }
        if (url.startsWith("https://qoder-ide.oss")) {
          return response("down", 503);
        }
        return response(catalogBody);
      },
    }),
  );
  assertEquals(noTexts.map((model) => model.displayName), [
    "Auto",
    "Qwen3.8-Max",
  ]);

  const storedModels = parseCatalog(catalogBody).map((model) => ({
    id: model.key,
    displayName: model.displayName,
    privateData: model.entry,
  }));
  const notes = await qoderProvider.models!.notes!(
    {
      models: [
        ...storedModels,
        {
          id: "freebie",
          displayName: "Freebie",
          privateData: { is_free: true },
        },
        {
          id: "promo",
          displayName: "Promo",
          privateData: { promotion: { description: { zh: "限时双倍" } } },
        },
      ],
    },
    context({ fetch: () => Promise.reject(new Error("notes must not fetch")) }),
  );
  const byModel = new Map(notes.map((note) => [note.modelId, note.text]));
  assertEquals(byModel.get("qmodel_38max"), {
    "en-US": "0.5x credit cost",
    "zh-CN": "0.5x 积分消耗",
  });
  assertEquals(byModel.has("auto"), false);
  assertEquals(byModel.get("freebie"), { "en-US": "Free", "zh-CN": "限免" });
  assertEquals(byModel.get("promo"), {
    "en-US": "限时双倍",
    "zh-CN": "限时双倍",
  });
});

// Requests

Deno.test("agent 请求投影指令、图片、限额、工具与工具结果", () => {
  const input = invokeInput();
  input.request.instructions = "You are a coding assistant.";
  input.request.messages = [{
    role: "user",
    content: [
      { type: "image", mediaType: "image/png", dataBase64: "AAAA" },
      { type: "text", text: "describe it" },
    ],
  }];
  input.request.reasoning = { enabled: true, effort: "high" };
  const body = buildRequestBody(
    input.model,
    input.request,
    accountData(input.resource!),
    requestIdentity(input.request),
  );

  const messages = body.messages as Record<string, JsonValue>[];
  assertEquals(messages[0].role, "system");
  assertEquals(messages[0].content, "You are a coding assistant.");
  assertEquals(messages[1].role, "user");
  assertEquals(messages[1].content, "");
  const contents = messages[1].contents as Record<string, JsonValue>[];
  assertEquals(contents[0].type, "image_url");
  assertEquals(contents[1].text, "describe it");
  assertEquals(
    (body.image_urls as string[])[0].startsWith("data:image/png;base64,"),
    true,
  );
  assertEquals(
    ((body.chat_context as Record<string, JsonValue>).imageUrls as string[])
      .length,
    1,
  );
  assertEquals(
    ((body.chat_context as Record<string, JsonValue>).text as Record<
      string,
      JsonValue
    >).text,
    "describe it",
  );
  assertEquals(
    (body.model_config as Record<string, JsonValue>).key,
    "qmodel_38max",
  );
  assertEquals(
    (body.model_config as Record<string, JsonValue>).is_reasoning,
    true,
  );
  assertEquals(
    (body.parameters as Record<string, JsonValue>).max_tokens,
    32_000,
  );
  assertEquals(
    (body.parameters as Record<string, JsonValue>).reasoning_effort,
    "high",
  );
  assertEquals(body.aliyun_user_type, "teams");
  assertEquals(body.agent_id, "agent_common");
  assertEquals(body.session_type, "qodercli");
  assertEquals(body.tools, []);
  assertEquals(
    (body.business as Record<string, JsonValue>).name,
    "describe it",
  );

  const toolInput = invokeInput();
  toolInput.request.tools = [{
    name: "echo",
    description: "Echo",
    parameters: { type: "object", properties: {}, required: [] },
  }];
  toolInput.request.messages = [
    { role: "user", content: [{ type: "text", text: "use echo" }] },
    {
      role: "assistant",
      text: "",
      thinking: "",
      replayState: null,
      toolCalls: [{
        index: 0,
        callId: "call-1",
        name: "echo",
        arguments: { text: "ping" },
      }],
    },
    {
      role: "tool",
      callId: "call-1",
      name: "echo",
      content: "ping",
      isError: false,
      parts: [],
    },
  ];
  toolInput.request.reasoning = { enabled: false, effort: null };
  const toolBody = buildRequestBody(
    toolInput.model,
    toolInput.request,
    { ...accountData(toolInput.resource!), userType: null },
    requestIdentity(toolInput.request),
  );

  const tools = toolBody.tools as Record<string, JsonValue>[];
  assertEquals((tools[0].function as Record<string, JsonValue>).name, "echo");
  const toolMessages = toolBody.messages as Record<string, JsonValue>[];
  const offset = toolInput.request.instructions ? 1 : 0;
  const assistant = toolMessages[offset + 1];
  assertEquals(
    (assistant.tool_calls as Record<string, JsonValue>[])[0].id,
    "call-1",
  );
  assertEquals(toolMessages[offset + 2].role, "tool");
  assertEquals(toolMessages[offset + 2].tool_call_id, "call-1");
  assertEquals(toolMessages[offset + 2].name, "echo");
  assertEquals(toolMessages[offset + 2].content, "ping");
  assertEquals(toolBody.aliyun_user_type, "personal_professional_trial");
  assertEquals(
    "reasoning_effort" in (toolBody.parameters as Record<string, JsonValue>),
    false,
  );
});

Deno.test("agent 请求优先投影 tool parts 中的文本与图片", () => {
  const input = invokeInput();
  input.request.messages = [
    {
      role: "assistant",
      text: "",
      thinking: "",
      replayState: null,
      toolCalls: [{
        index: 0,
        callId: "call-image",
        name: "read_image",
        arguments: {},
      }],
    },
    {
      role: "tool",
      callId: "call-image",
      name: "read_image",
      content: "stale fallback",
      isError: false,
      parts: [
        { type: "text", text: "image follows" },
        { type: "image", mediaType: "image/png", dataBase64: "AQID" },
      ],
    },
  ];
  const body = buildRequestBody(
    input.model,
    input.request,
    accountData(input.resource!),
    requestIdentity(input.request),
  );
  const messages = body.messages as Record<string, JsonValue>[];
  const tool = messages.find((message) => message.role === "tool");
  assert(tool !== undefined);
  assertEquals(tool.content, "");
  assertEquals(tool.contents, [
    { type: "text", text: "image follows" },
    {
      type: "image_url",
      image_url: { url: "data:image/png;base64,AQID" },
    },
  ]);
});

Deno.test("fast 模式打开 highspeed 开关,request identity 按会话稳定", () => {
  const input = invokeInput();
  input.model.privateData = {
    key: "qmodel_38max",
    function_switches: [
      {
        key: "HighSpeed",
        type: "bool",
        options: { true: { label: "Fast" }, false: {} },
      },
      { key: "vision_hint", type: "enum", options: { auto: {} } },
    ],
  };
  input.request.latency = "fast";
  const fast = buildRequestBody(
    input.model,
    input.request,
    accountData(input.resource!),
    requestIdentity(input.request),
  );
  // 目录里的原始拼写保留;只有 highspeed 生效。
  assertEquals((fast.business as Record<string, JsonValue>).feature_switches, {
    HighSpeed: true,
  });

  input.model.privateData = {
    key: "qmodel_38max",
    function_switches: [{
      key: "vision_hint",
      type: "bool",
      options: { true: {}, false: {} },
    }],
  };
  const unrelated = buildRequestBody(
    input.model,
    input.request,
    accountData(input.resource!),
    requestIdentity(input.request),
  );
  assertEquals(
    "feature_switches" in (unrelated.business as Record<string, JsonValue>),
    false,
  );

  input.request.latency = "standard";
  const standard = buildRequestBody(
    input.model,
    input.request,
    accountData(input.resource!),
    requestIdentity(input.request),
  );
  assertEquals(
    "feature_switches" in (standard.business as Record<string, JsonValue>),
    false,
  );
  assertEquals(fast.session_id, "conversation-1");
  assertEquals(fast.request_set_id, standard.request_set_id);
  assert(fast.request_id !== standard.request_id);
});

// Stream

Deno.test("Qoder tool argument deltas preserve repeated fragments", async () => {
  const fragments = ['{"text":"', "a", "a", '"}'];
  const events = await collect(invokeInput(), [
    ...fragments.map((arguments_, index) =>
      chunk({
        tool_calls: [{
          index: 0,
          ...(index === 0
            ? { id: "call-repeat", function: { name: "echo", arguments: arguments_ } }
            : { function: { arguments: arguments_ } }),
        }],
      })
    ),
    envelope("[DONE]"),
  ]);
  assertEquals(
    events.filter((event) => event.type === "tool-call-arguments-delta")
      .map((event) => event.delta),
    fragments,
  );
});

Deno.test("Qoder tool message snapshots reconcile repeated and growing arguments", async () => {
  const events = await collect(invokeInput(), [
    chunk({
      tool_calls: [{
        index: 0,
        id: "call-snapshot",
        function: { name: "echo", arguments: '{"text":"' },
      }],
    }),
    ...['{"text":"', '{"text":"aa"}', '{"text":"aa"}'].map((arguments_) =>
      envelope({
        choices: [{
          message: {
            tool_calls: [{
              index: 0,
              id: "call-snapshot",
              function: { name: "echo", arguments: arguments_ },
            }],
          },
        }],
      })
    ),
    envelope("[DONE]"),
  ]);
  assertEquals(
    events.filter((event) => event.type === "tool-call-arguments-delta")
      .map((event) => event.delta),
    ['{"text":"', 'aa"}'],
  );
});

for (const field of ["content", "reasoning_content"]) {
  Deno.test(`Qoder repeated ${field} snapshots emit only new suffixes`, async () => {
    const events = await collect(invokeInput(), [
      ...["hello", "hello", "hello!"].map((text) =>
        envelope({
          choices: [{ message: { [field]: text } }],
        })
      ),
      envelope("[DONE]"),
    ]);
    const type = field === "content" ? "text-delta" : "thinking-delta";
    assertEquals(
      events.flatMap((event) =>
        (event.type === "text-delta" || event.type === "thinking-delta") && event.type === type
          ? [event.text]
          : []
      ),
      ["hello", "!"],
    );
  });
}

Deno.test("agent 流映射文本、思考、工具、usage 与终止原因,并修复碎片帧", async () => {
  const input = invokeInput();
  const events = await collect(input, [
    chunk({ content: "", reasoning_content: "", role: "assistant" }),
    chunk({ content: "", reasoning_content: "We need" }),
    chunk({ content: "pong" }),
    chunk({
      tool_calls: [{
        index: 0,
        id: "call-1",
        type: "function",
        function: { name: "echo", arguments: '{"text":' },
      }],
    }),
    chunk({ tool_calls: [{ index: 0, function: { arguments: '"ping"}' } }] }),
    envelope({
      choices: [],
      usage: {
        prompt_tokens: 10,
        completion_tokens: 5,
        total_tokens: 15,
        completion_tokens_details: { reasoning_tokens: 3 },
        prompt_tokens_details: { cached_tokens: 4 },
      },
    }),
    envelope("[DONE]"),
  ]);

  const text = events.filter((event) => event.type === "text-delta").map((
    event,
  ) => event.type === "text-delta" ? event.text : "").join("");
  assertEquals(text, "pong");
  const start = events.find((event) => event.type === "tool-call-start");
  assert(start?.type === "tool-call-start" && start.callId === "call-1");
  const toolArgs = events
    .filter((event) => event.type === "tool-call-arguments-delta")
    .map((event) => event.type === "tool-call-arguments-delta" ? event.delta : "")
    .join("");
  assertEquals(toolArgs, '{"text":"ping"}');
  const usage = events.find((event) => event.type === "usage");
  assert(usage?.type === "usage");
  assertEquals(usage.usage.inputTokens, 10);
  assertEquals(usage.usage.cacheReadTokens, 4);
  assertEquals(usage.usage.reasoningTokens, 3);
  const done = events.find((event) => event.type === "done");
  assert(done?.type === "done" && done.reason === "tool-use");
  assertEquals(
    events.filter((event) => event.type === "thinking-delta").map((event) => event.type),
    ["thinking-delta"],
  );

  const fragmented = await collect(invokeInput(), [
    'data:{"headers":{},"body":"{\\"choices\\":[{\\"delta\\":{\\"content\\":\\"po',
    'ng\\"},\\"index\\":0}]}","statusCodeValue":200}',
    "",
    envelope("[DONE]"),
  ]);
  const fragmentedText = fragmented.filter((event) => event.type === "text-delta").map((event) =>
    event.type === "text-delta" ? event.text : ""
  ).join("");
  assertEquals(fragmentedText, "pong");
});

Deno.test("agent 流分类 body 内与信封失败", async () => {
  const input = invokeInput();
  const cases: Array<[string[], (error: QoderChatError) => boolean]> = [
    [
      [envelope({ code: "105", message: "Login expired" })],
      isAuthenticationError,
    ],
    [
      [envelope({ code: "105", message: "Login expired" }, 403)],
      isAuthenticationError,
    ],
    [
      [envelope({ code: "EXCEED_QUOTA", message: "[EXCEED_QUOTA]" })],
      isQuotaError,
    ],
    [[envelope({ code: "10605", message: "model is queued" })], isQueuedError],
  ];
  for (const [lines, matches] of cases) {
    let caught: QoderChatError | null = null;
    try {
      await collect(input, lines);
    } catch (error) {
      assert(
        error instanceof QoderChatError,
        `expected QoderChatError for ${lines[0]}`,
      );
      caught = error;
    }
    assert(
      caught !== null && matches(caught),
      `unclassified: ${caught?.message}`,
    );
  }

  let transport = "";
  try {
    await collect(input, [], 500);
  } catch (error) {
    transport = error instanceof Error ? error.message : String(error);
  }
  assert(transport.includes("500"));
});

// Provider

type StubResponse = {
  status: number;
  headers: Record<string, string>;
  body: string;
};

function invokeProvider(
  resource: ResourceSnapshot | null,
  handlers: {
    fetch?: (url: string) => StubResponse;
    stream?: (url: string, call: number) => string[];
  } = {},
) {
  const events: ModelEvent[] = [];
  const fetches: string[] = [];
  const streams: string[] = [];
  const result = qoderProvider.invoke(
    invokeInput(resource),
    { emit: (event) => void events.push(event) },
    context({
      fetch: (url) => {
        fetches.push(url);
        return handlers.fetch?.(url) ?? response({});
      },
      stream: (url) => {
        streams.push(url);
        return streamResponse(handlers.stream?.(url, streams.length) ?? []);
      },
    }),
  );
  return { result, events, fetches, streams };
}

Deno.test("Qoder 首字超时只失败当前请求,不轮换令牌或永久失效账号", async () => {
  const attempt = invokeProvider(
    qoderSnapshot(account(), "qoder-provider-first-token-timeout"),
    {
      stream: () => [
        envelope({ code: "UPSTREAM_TIMEOUT", message: "first token timeout" }),
      ],
    },
  );

  const result = await attempt.result;
  assertEquals(result.status, "request-error");
  assert("message" in result && result.message.includes("first token timeout"));
  assert(!("patch" in result && result.patch !== undefined));
  assertEquals(attempt.fetches, []);
  assertEquals(attempt.streams.length, 1);
});

Deno.test("Qoder 离线会话是认证失效,不能当作普通请求错误", async () => {
  const attempt = invokeProvider(
    qoderSnapshot(
      account({ refresh_token: null }),
      "qoder-provider-offline-session",
    ),
    {
      stream: () => [
        envelope({ code: 12153, message: "Offline user session not found" }),
      ],
    },
  );

  const result = await attempt.result;
  assertEquals(result.status, "resource-error");
  assert("patch" in result && result.patch !== undefined);
  assertEquals(result.patch.state, {
    status: "invalid",
    message: "Qoder authorization expired; sign in again",
  });
  assertEquals(attempt.fetches, []);
});

Deno.test("provider 在同 resourceId 换号后使用新凭证签名", async () => {
  const id = "qoder-provider-account-replacement";
  const users: string[] = [];
  const signedIdentities: string[] = [];
  const harness = recordingContext({
    stream: (_url, init) => {
      users.push(init?.headers?.["cosy-user"] ?? "");
      const authorization = init?.headers?.authorization ?? "";
      const payload = authorization.slice("Bearer COSY.".length).split(".")[0];
      const decoded = JSON.parse(atob(payload)) as Record<string, JsonValue>;
      assert(typeof decoded.info === "string");
      signedIdentities.push(decoded.info);
      return streamResponse([chunk({ content: "pong" }), envelope("[DONE]")]);
    },
  });

  const first = await qoderProvider.invoke(
    invokeInput(qoderSnapshot(account({ machine_id: "" }), id)),
    { emit: () => {} },
    harness.context,
  );
  const second = await qoderProvider.invoke(
    invokeInput(qoderSnapshot(
      account({
        security_oauth_token: "access-new",
        refresh_token: "refresh-new",
        user_id: "user-2",
        machine_id: "",
      }),
      id,
    )),
    { emit: () => {} },
    harness.context,
  );

  assertEquals(first.status, "completed");
  assertEquals(second.status, "completed");
  assertEquals(users, ["user-1", "user-2"]);
  assertEquals(signedIdentities.length, 2);
  assert(signedIdentities[0] !== signedIdentities[1]);
});

Deno.test("provider 在 A→B→C 后忽略在途 A 回读,缓存继续保存 C", async () => {
  const id = "qoder-provider-stale-readback";
  const resource = qoderSnapshot(account(), id);
  const original = accountData(resource);
  let markStarted!: () => void;
  const started = new Promise<void>((resolve) => markStarted = resolve);
  let release!: () => void;
  const blocked = new Promise<void>((resolve) => release = resolve);
  const harness = recordingContext({
    stream: async () => {
      markStarted();
      await blocked;
      return streamResponse([chunk({ content: "pong" }), envelope("[DONE]")]);
    },
  });

  const inFlight = qoderProvider.invoke(
    invokeInput(resource),
    { emit: () => {} },
    harness.context,
  );
  await started;
  const second = await sharedRefreshAccessToken(
    id,
    original,
    context({
      fetch: () =>
        response({
          device_token: "access-b",
          refresh_token: "refresh-b",
        }),
    }),
  );
  assert(second !== null);
  const third = await sharedRefreshAccessToken(
    id,
    second,
    context({
      fetch: () =>
        response({
          device_token: "access-c",
          refresh_token: "refresh-c",
        }),
    }),
  );
  assert(third !== null);
  release();

  const outcome = await inFlight;
  assert(outcome.status === "completed" && outcome.patch !== undefined);
  const persisted = accountData({
    ...resource,
    privateData: outcome.patch.privateData!,
  });
  assertEquals(persisted, third);

  let refreshedFrom = "";
  await sharedRefreshAccessToken(
    id,
    original,
    context({
      fetch: (_url, init) => {
        const body = JSON.parse(init?.body ?? "{}") as Record<string, string>;
        refreshedFrom = body.refresh_token;
        return response({
          device_token: "access-next",
          refresh_token: "refresh-next",
        });
      },
    }),
  );
  assertEquals(refreshedFrom, third.refreshToken);
});

Deno.test("provider access-only 在预刷新窗口内仍调用,仅真实拒绝失效", async () => {
  const expiring = invokeProvider(
    qoderSnapshot(
      account({
        refresh_token: null,
        access_expires_at_ms: Date.now() + 30 * 60 * 1000,
      }),
      "qoder-provider-access-only-expiring",
    ),
    { stream: () => [chunk({ content: "pong" }), envelope("[DONE]")] },
  );
  assertEquals(await expiring.result, { status: "completed" });
  assertEquals(expiring.fetches, []);
  assertEquals(expiring.streams.length, 1);

  const rejected = invokeProvider(
    qoderSnapshot(
      account({
        refresh_token: null,
        access_expires_at_ms: Date.now() + 30 * 60 * 1000,
      }),
      "qoder-provider-access-only-rejected",
    ),
    { stream: () => [envelope({ code: "105", message: "Login expired" })] },
  );
  const rejection = await rejected.result;
  assert(rejection.status === "resource-error");
  assert(rejection.message.includes("Login expired"));
  assertEquals(rejection.patch.state, {
    status: "invalid",
    message: "Qoder authorization expired; sign in again",
  });
  assertEquals(rejected.fetches, []);
  assertEquals(rejected.streams.length, 1);

  const ordinary = invokeProvider(
    qoderSnapshot(
      account({ refresh_token: null }),
      "qoder-provider-access-only-ordinary",
    ),
    { stream: () => [chunk({ content: "pong" }), envelope("[DONE]")] },
  );
  assertEquals(await ordinary.result, { status: "completed" });
  assertEquals(ordinary.fetches, []);
  assertEquals(ordinary.streams.length, 1);
});

Deno.test("provider 完成一轮并映射额度/缺失账号", async () => {
  const completed = invokeProvider(
    qoderSnapshot(account(), "qoder-provider-ok"),
    {
      stream: () => [chunk({ content: "pong" }), envelope("[DONE]")],
    },
  );
  assertEquals(await completed.result, { status: "completed" });
  assert(completed.events.some((event) => event.type === "text-delta"));

  const { result: throttled } = invokeProvider(
    qoderSnapshot(account(), "qoder-provider-quota"),
    {
      stream: () => [envelope({ code: "EXCEED_QUOTA", message: "[EXCEED_QUOTA]" })],
    },
  );
  const outcome = await throttled;
  assertEquals(outcome.status, "resource-error");
  const state = "patch" in outcome ? outcome.patch?.state : undefined;
  assert(state?.status === "cooling");

  const missing = invokeProvider(null);
  assertEquals(await missing.result, {
    status: "request-error",
    message: "add a Qoder account before calling Qoder",
  });
  assertEquals(missing.fetches, []);
  assertEquals(missing.streams, []);
});

Deno.test("Qoder 预刷新保持 auxiliary,agent 流标记 model 且不泄露凭证", async () => {
  const events: ModelEvent[] = [];
  let refreshBody = "";
  const harness = recordingContext({
    fetch: (url, init) => {
      assertEquals(url, "https://openapi.qoder.sh/api/v1/deviceToken/refresh");
      refreshBody = init?.body ?? "";
      return response({
        device_token: "access-new",
        refresh_token: "refresh-new",
        expires_in: 3_600,
        refresh_token_expires_in: 3_600,
      });
    },
    stream: () => ({
      status: 200,
      headers: {},
      lines: sse([chunk({ content: "pong" }), envelope("[DONE]")]),
    }),
  });

  const result = await qoderProvider.invoke(
    invokeInput(qoderSnapshot(
      account({ access_expires_at_ms: Date.now() - 1 }),
      "qoder-identity-preflight",
    )),
    { emit: (event) => void events.push(event) },
    harness.context,
  );

  assertEquals(result.status, "completed");
  assertEquals(harness.calls.map((call) => call.kind), ["fetch", "stream"]);
  const [refresh, model] = harness.calls;
  assert(
    refresh.init?.purpose === undefined,
    "Qoder refresh must stay unmarked so it cannot claim the model record",
  );
  assertEquals(model.init?.purpose, "model");
  assert(
    refreshBody.includes("refresh-old"),
    "fixture must exercise the real refresh request",
  );
  assertNoRawCredentials(model);
  assert(
    events.some((event) => event.type === "done"),
    "model stream should finish",
  );
});

Deno.test("Qoder 流内与 HTTP 认证失败只刷新一次,每次模型重试都标记 model", async () => {
  const cases: Array<
    [
      string,
      () => {
        status: number;
        headers: Record<string, string>;
        lines: AsyncGenerator<string>;
      },
    ]
  > = [
    ["mid-stream 105", () => ({
      status: 200,
      headers: {},
      lines: sse([envelope({ code: "105", message: "Login expired" })]),
    })],
    ["mid-stream offline session", () => ({
      status: 200,
      headers: {},
      lines: sse([
        envelope({ code: 12153, message: "Offline user session not found" }),
      ]),
    })],
    ["HTTP 401", () => ({
      status: 401,
      headers: {},
      lines: sse([JSON.stringify({ message: "HTTP 401 from Qoder" })]),
    })],
    ["HTTP 403", () => ({
      status: 403,
      headers: {},
      lines: sse([JSON.stringify({ message: "HTTP 403 from Qoder" })]),
    })],
  ];
  for (const [label, failure] of cases) {
    const events: ModelEvent[] = [];
    let streamCount = 0;
    const refreshBodies: string[] = [];
    const harness = recordingContext({
      fetch: (url, init) => {
        assertEquals(
          url,
          "https://openapi.qoder.sh/api/v1/deviceToken/refresh",
        );
        refreshBodies.push(init?.body ?? "");
        return response({
          device_token: "access-new",
          refresh_token: "refresh-new",
        });
      },
      stream: () => {
        streamCount += 1;
        return streamCount === 1 ? failure() : {
          status: 200,
          headers: {},
          lines: sse([chunk({ content: "pong" }), envelope("[DONE]")]),
        };
      },
    });

    const result = await qoderProvider.invoke(
      invokeInput(qoderSnapshot(account(), `qoder-identity-${label}`)),
      { emit: (event) => void events.push(event) },
      harness.context,
    );

    assertEquals(result.status, "completed");
    assertEquals(harness.calls.map((call) => call.kind), [
      "stream",
      "fetch",
      "stream",
    ]);
    const [first, refresh, second] = harness.calls;
    assert(first.url.startsWith("https://api1.qoder.sh/algo/"));
    assert(second.url.startsWith("https://api1.qoder.sh/algo/"));
    const credentials = "patch" in result ? result.patch?.privateData : undefined;
    assert(credentials && typeof credentials === "object" && !Array.isArray(credentials));
    assertEquals(credentials.security_oauth_token, "access-new");
    assertEquals(credentials.refresh_token, "refresh-new");
    assertEquals(first.init?.purpose, "model");
    assert(
      refresh.init?.purpose === undefined,
      "Qoder auth refresh must stay unmarked so it cannot claim the model record",
    );
    assertEquals(second.init?.purpose, "model");
    assertEquals(refreshBodies.length, 1);
    assert(
      refreshBodies[0].includes("refresh-old"),
      "fixture must exercise the real refresh",
    );
    assertNoRawCredentials(first);
    assertNoRawCredentials(second);
    assert(
      events.some((event) => event.type === "done"),
      "model retry should finish",
    );
  }
});

Deno.test({
  name: "Qoder worker 在编码和签名前应用完整 extraParams,且不污染 auxiliary 请求",
  timeout: 20_000,
  async fn() {
    const serverRoot = fileURLToPath(new URL("../../", import.meta.url));
    const workerPath = fileURLToPath(new URL("../../src/plugin/sdk/worker.ts", import.meta.url));
    const importMap = fileURLToPath(
      new URL("../../src/plugin/sdk/import-map.json", import.meta.url),
    );
    const entry = fileURLToPath(new URL("../build-in/qoder-auth/main.ts", import.meta.url));
    const child = new Deno.Command("deno", {
      args: [
        "run",
        "--quiet",
        "--no-config",
        "--no-lock",
        "--no-npm",
        "--no-remote",
        "--no-prompt",
        `--allow-read=${serverRoot}`,
        "--allow-sys",
        `--import-map=${importMap}`,
        workerPath,
        entry,
      ],
      stdin: "piped",
      stdout: "piped",
      stderr: "piped",
      signal: AbortSignal.timeout(15_000),
    }).spawn();
    const writer = child.stdin.getWriter();
    const reader = child.stdout.getReader();
    const encoder = new TextEncoder();
    const decoder = new TextDecoder();
    let pending = new Uint8Array();
    let clean = false;

    async function writeMessage(value: unknown): Promise<void> {
      const payload = encoder.encode(JSON.stringify(value));
      const frame = new Uint8Array(4 + payload.length);
      new DataView(frame.buffer).setUint32(0, payload.length, true);
      frame.set(payload, 4);
      await writer.write(frame);
    }

    async function take(count: number): Promise<Uint8Array> {
      while (pending.length < count) {
        const next = await reader.read();
        if (next.done) throw new Error("Qoder worker closed stdout before completing the request");
        const combined = new Uint8Array(pending.length + next.value.length);
        combined.set(pending);
        combined.set(next.value, pending.length);
        pending = combined;
      }
      const result = pending.slice(0, count);
      pending = pending.slice(count);
      return result;
    }

    type Message = {
      type: string;
      id: string;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: string;
    };

    async function readMessage(): Promise<Message> {
      const header = await take(4);
      const length = new DataView(header.buffer).getUint32(0, true);
      return JSON.parse(decoder.decode(await take(length))) as Message;
    }

    try {
      const input = invokeInput(qoderSnapshot(
        account({ access_expires_at_ms: Date.now() - 1 }),
        "qoder-worker-extra-params",
      ));
      const requestId = "qoder-worker-extra-params-request";
      await writeMessage({
        type: "request",
        id: requestId,
        method: "provider.invoke",
        params: {
          providerId: "qoder",
          model: input.model,
          resource: input.resource,
          request: input.request,
          requestOverrides: {
            headers: { "x-client-override": "user" },
            extraParams: {
              temperature: 0.2,
              parameters: { reasoning_effort: "high", custom: { nested: true } },
              chat_context: { extra: { custom: "merged" } },
            },
          },
        },
      });

      const refresh = await readMessage();
      assertEquals(refresh.type, "host_call");
      assertEquals(refresh.method, "network.fetch");
      assertEquals(refresh.params?.purpose, undefined);
      assertEquals(
        (refresh.params?.headers as Record<string, string>)["x-client-override"],
        undefined,
      );
      assertEquals(JSON.parse(String(refresh.params?.body)), {
        refresh_token: "refresh-old",
        machine_id: "11111111-1111-4111-8111-111111111111",
      });
      await writeMessage({
        type: "host_result",
        id: refresh.id,
        result: {
          status: 200,
          headers: {},
          body: JSON.stringify({
            device_token: "access-new",
            refresh_token: "refresh-new",
            expires_in: 7_200,
          }),
        },
      });

      const opened = await readMessage();
      assert(
        opened.type === "host_call",
        `expected encoded model host call, received ${JSON.stringify(opened)}`,
      );
      assertEquals(opened.method, "network.stream.open");
      const model = opened.params as unknown as NetworkRequestInit & { url: string };
      assertEquals(model.purpose, "model");
      assertEquals(model.headers?.["x-client-override"], "user");
      assertEquals((model as Record<string, unknown>).extraParamsApplied, true);
      assert(typeof model.body === "string");
      const decoded = JSON.parse(
        decoder.decode(qoderDecode(model.body)),
      ) as Record<string, JsonValue>;
      assertEquals(decoded.stream, true);
      assertEquals(decoded.temperature, 0.2);
      assertEquals(decoded.parameters, {
        max_tokens: 32_000,
        reasoning_effort: "high",
        custom: { nested: true },
      });
      const chatContext = decoded.chat_context as Record<string, JsonValue>;
      const extra = chatContext.extra as Record<string, JsonValue>;
      assertEquals(extra.custom, "merged");
      assertEquals(extra.modelConfig, {
        key: "qmodel_38max",
        is_reasoning: true,
        is_vl: true,
      });
      assert(extra.originalContent !== undefined);

      const authorization = model.headers?.authorization ?? "";
      assert(authorization.startsWith("Bearer COSY."));
      const [payload, signature] = authorization.slice("Bearer COSY.".length).split(".");
      const path = new URL(model.url).pathname.replace(/^\/algo/, "");
      const expectedSignature = md5Hex(
        `${payload}\n${model.headers?.["cosy-key"]}\n${
          model.headers?.["cosy-date"]
        }\n${model.body}\n${path}`,
      );
      assertEquals(signature, expectedSignature);

      await writeMessage({
        type: "host_result",
        id: opened.id,
        result: { streamId: "qoder-stream", status: 200, headers: {} },
      });
      let final: Message | null = null;
      let sawDone = false;
      while (final === null) {
        const message = await readMessage();
        if (message.type === "event") {
          sawDone ||= (message as Record<string, unknown>).event !== undefined &&
            ((message as Record<string, unknown>).event as Record<string, unknown>).type === "done";
          continue;
        }
        if (message.type === "result") {
          assertEquals(message.id, requestId);
          final = message;
          continue;
        }
        if (message.method === "network.stream.read") {
          await writeMessage({
            type: "host_result",
            id: message.id,
            result: {
              lines: [chunk({ content: "pong" }), envelope("[DONE]")],
              done: true,
            },
          });
        } else if (message.method === "network.stream.close") {
          await writeMessage({ type: "host_result", id: message.id, result: null });
        } else {
          throw new Error(`unexpected Qoder host call: ${message.method}`);
        }
      }
      assertEquals(final.error, undefined);
      assertEquals(final.result?.status, "completed");
      assert(sawDone);

      const invalidCases = [
        ["protected", { stream: false }, "cannot replace stream"],
        [
          "over-limit",
          { parameters: { max_tokens: 32_001 } },
          "exceeds the configured output limit",
        ],
        ["zero-limit", { parameters: { max_tokens: 0 } }, "must be a positive integer"],
        ["parameters-shape", { parameters: null }, "parameters must remain an object"],
        ["cache-key", { session_id: "other" }, "cannot replace session_id"],
      ] as const;
      for (const [label, extraParams, message] of invalidCases) {
        await writeMessage({
          type: "request",
          id: `qoder-worker-${label}`,
          method: "provider.invoke",
          params: {
            providerId: "qoder",
            model: input.model,
            resource: input.resource,
            request: input.request,
            requestOverrides: { extraParams },
          },
        });
        const rejected = await readMessage();
        assert(
          rejected.type === "result",
          `${label} must fail before a model host call, received ${JSON.stringify(rejected)}`,
        );
        assertEquals(rejected.result?.status, "request-error");
        assert(String(rejected.result?.message).includes(message));
      }

      const disabledId = "qoder-worker-disabled-extra-params";
      await writeMessage({
        type: "request",
        id: disabledId,
        method: "provider.invoke",
        params: {
          providerId: "qoder",
          model: input.model,
          resource: input.resource,
          request: input.request,
          requestOverrides: { extraParams: null },
        },
      });
      const disabled = await readMessage();
      assert(
        disabled.type === "host_call",
        `disabled null must reach the model host call, received ${JSON.stringify(disabled)}`,
      );
      assertEquals(disabled.method, "network.stream.open");
      const disabledBody = JSON.parse(
        decoder.decode(qoderDecode(String(disabled.params?.body))),
      ) as Record<string, JsonValue>;
      assertEquals(disabledBody.temperature, undefined);
      assertEquals(disabledBody.parameters, {
        max_tokens: 32_000,
        reasoning_effort: "medium",
      });
      await writeMessage({
        type: "host_result",
        id: disabled.id,
        result: { streamId: "qoder-disabled-stream", status: 200, headers: {} },
      });
      for (;;) {
        const message = await readMessage();
        if (message.type === "host_call" && message.method === "network.stream.read") {
          await writeMessage({
            type: "host_result",
            id: message.id,
            result: {
              lines: [chunk({ content: "disabled" }), envelope("[DONE]")],
              done: true,
            },
          });
        } else if (message.type === "host_call" && message.method === "network.stream.close") {
          await writeMessage({ type: "host_result", id: message.id, result: null });
        } else if (message.type === "result") {
          assertEquals(message.id, disabledId);
          assertEquals(message.error, undefined);
          assertEquals(message.result?.status, "completed");
          break;
        }
      }
      clean = true;
    } finally {
      if (!clean) {
        try {
          child.kill("SIGKILL");
        } catch {
          // The worker may already have exited after reporting the failure.
        }
      }
      try {
        await writer.close();
      } catch {
        // Closing an already terminated worker is cleanup only.
      }
      const status = await child.status;
      const stderr = await new Response(child.stderr).text();
      reader.releaseLock();
      if (clean) assert(status.success, `Qoder worker failed: ${stderr}`);
    }
  },
});
