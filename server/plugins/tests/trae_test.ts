import type { JsonValue, PluginContext } from "cursor-byok:plugin";
import type { ModelSnapshot } from "cursor-byok:model";
import type { LlmRequest, ModelEvent } from "cursor-byok:provider";
import {
  assert,
  assertEquals,
  context,
  jwt,
  request,
  response,
  snapshot,
  sse,
  streamResponse,
} from "./helpers.ts";
import { traeBrowserOAuth } from "../build-in/trae-auth/oauth.ts";
import { traeModels } from "../build-in/trae-auth/models.ts";
import { traeProvider } from "../build-in/trae-auth/provider.ts";
import {
  accountExpiring,
  accountPrivateData,
  credentialImport,
  parseCreditUsage,
  parsePlanType,
  planFromPacks,
  presentAccount,
  refreshAccessToken,
  refreshAccount,
  sharedRefreshAccessToken,
} from "../build-in/trae-auth/resources.ts";
import type { AccountData } from "../build-in/trae-auth/resources.ts";
import { streamTraeChat, TraeChatError } from "../build-in/trae-auth/stream.ts";

const account: AccountData = {
  accessToken: "fake-token",
  refreshToken: null,
  userId: "user-1",
  displayName: null,
  machineId: "machine-1",
  deviceId: "device-1",
  accessExpiresAtMs: null,
  refreshExpiresAtMs: null,
  planType: null,
  credit: null,
};

const DEVICE_TYPE = Deno.build.os === "darwin"
  ? "mac"
  : Deno.build.os === "windows"
  ? "windows"
  : "linux";

const expiringAccount = {
  access_token: "token-old",
  refresh_token: "refresh-1",
  user_id: "user-1",
  display_name: null,
  machine_id: "machine-1",
  device_id: "device-1",
  access_expires_at_ms: Date.now() - 1_000,
  refresh_expires_at_ms: Date.now() + 30 * 24 * 60 * 60_000,
};

function accountResource(
  privateData: JsonValue = accountPrivateData(account),
  id = "trae-resource",
) {
  return snapshot("trae-account", "user-1", privateData, id);
}

function collect(): {
  events: ModelEvent[];
  output: { emit(event: ModelEvent): void };
} {
  const events: ModelEvent[] = [];
  return { events, output: { emit: (event) => events.push(event) } };
}

const model: ModelSnapshot = {
  id: "glm-5.3",
  displayName: "GLM-5.3",
  privateData: { function: "solo_work_remote" },
};

async function failureOf(lines: string[], status = 200): Promise<unknown> {
  const ctx = context({ stream: () => streamResponse(lines, status) });
  const { output } = collect();
  try {
    await streamTraeChat({ model, request: request(), account }, output, ctx);
  } catch (error) {
    return error;
  }
  throw new Error("expected streamTraeChat to throw");
}

// OAuth

Deno.test("浏览器授权携带 Trae CN 客户端、回调和稳定设备", async () => {
  assertEquals(traeBrowserOAuth.callback?.path, "/authorize");
  const begun = await traeBrowserOAuth.begin(
    { redirectUri: "http://127.0.0.1:43127/authorize", state: "state-1" },
    context({}),
  );
  const url = new URL(begun.authorizationUrl);
  assertEquals(url.origin + url.pathname, "https://www.trae.cn/authorization");
  assertEquals(url.searchParams.get("client_id"), "ono9krqynydwx5");
  assertEquals(url.searchParams.get("login_channel"), "native_ide");
  assert(url.searchParams.get("login_trace_id")?.match(/^[0-9a-f-]{36}$/));
  assertEquals(
    url.searchParams.get("auth_callback_url"),
    "http://127.0.0.1:43127/authorize",
  );
  assert(url.searchParams.get("device_id")?.match(/^[1-9]\d{15}$/));
  assertEquals(
    url.searchParams.get("x_device_id"),
    url.searchParams.get("device_id"),
  );
  assertEquals(
    url.searchParams.get("x_machine_id"),
    url.searchParams.get("machine_id"),
  );
  assert(url.searchParams.get("machine_id")?.match(/^[0-9a-f]{32}$/));
  assertEquals(begun.session, {
    machineId: url.searchParams.get("machine_id"),
    deviceId: url.searchParams.get("device_id"),
  });
});

Deno.test("浏览器回调读取令牌对,refresh-only 走兑换,非法 JSON 被拒绝", async () => {
  const token = jwt({ sub: "user-1", exp: 2_000_000_000 });
  const resources = await traeBrowserOAuth.complete(
    { machineId: "machine-1", deviceId: "1234567890123456" },
    {
      redirectUri: "http://127.0.0.1:43127/authorize",
      parameters: {
        userJwt: JSON.stringify({ Token: token, RefreshToken: "refresh-1" }),
        userInfo: JSON.stringify({ UserID: "user-1", ScreenName: "Trae User" }),
      },
    },
    context({}),
  );
  assertEquals(resources.length, 1);
  assertEquals(resources[0].key, "trae-cn:user-1");
  assertEquals(resources[0].privateData, {
    access_token: token,
    refresh_token: "refresh-1",
    user_id: "user-1",
    display_name: "Trae User",
    machine_id: "machine-1",
    device_id: "1234567890123456",
    access_expires_at_ms: 2_000_000_000_000,
    refresh_expires_at_ms: null,
    plan_type: null,
    credit: null,
  });

  let requested = "";
  const refreshed = await traeBrowserOAuth.complete(
    { machineId: "machine-1", deviceId: "1234567890123456" },
    {
      redirectUri: "http://127.0.0.1:43127/authorize",
      parameters: { data: "refresh-old" },
    },
    context({
      fetch: (url, init) => {
        requested = `${url}\n${init?.body}`;
        return response({
          Result: {
            Token: "token-new",
            RefreshToken: "refresh-new",
            TokenExpireAt: 2_000_000_000,
            UserInfo: JSON.stringify({
              UserID: "user-1",
              ScreenName: "Trae User",
            }),
          },
        });
      },
    }),
  );
  assert(
    requested.includes(
      "https://api.trae.com.cn/cloudide/api/v3/trae/oauth/ExchangeToken",
    ),
  );
  assert(requested.includes('"RefreshToken":"refresh-old"'));
  assertEquals(refreshed[0].privateData, {
    access_token: "token-new",
    refresh_token: "refresh-new",
    user_id: "user-1",
    display_name: "Trae User",
    machine_id: "machine-1",
    device_id: "1234567890123456",
    access_expires_at_ms: 2_000_000_000_000,
    refresh_expires_at_ms: null,
    plan_type: null,
    credit: null,
  });

  const failure = await traeBrowserOAuth.complete(
    { machineId: "machine-1", deviceId: "1234567890123456" },
    { redirectUri: "", parameters: { userJwt: "not-json" } },
    context({}),
  ).then(() => null, (cause: unknown) => cause);
  assert(failure instanceof Error);
  assert(failure.message.includes("userJwt"));
});

// Models

Deno.test("models.list 按顺序询问每个聊天 function,首个归属生效,请求头带账号设备", async () => {
  const calls: {
    url: string;
    method?: string;
    headers: Record<string, string>;
    body: string;
  }[] = [];
  const ctx = context({
    fetch: (url, init) => {
      if (url.includes("/api/remote/v1/models")) {
        return response({ data: { list: [] } });
      }
      calls.push({
        url,
        method: init?.method,
        headers: init?.headers ?? {},
        body: init?.body ?? "",
      });
      if (Array.isArray(JSON.parse(init?.body ?? "{}")["functions"])) {
        return response({ function_configs: [] });
      }
      const fn = JSON.parse(init?.body ?? "{}")["function"];
      if (fn === "solo_work_remote") {
        return response({
          config_info_list: [
            {
              config_name: "glm-5.3",
              usage: "chat_completion",
              config_source: 1,
              display_config: { display_name: "GLM-5.3" },
              model_detail_list: [{ max_tokens: 8192 }],
            },
            {
              config_name: "shared",
              usage: "chat_completion",
              config_source: 1,
              display_config: { display_name: "Shared (remote)" },
            },
            // 内部辅助配置、账号自定义模型和无 config_name 的行都不能出现在模型表里。
            { config_name: "summary", usage: "summary", config_source: 1 },
            {
              config_name: "my-custom",
              usage: "chat_completion",
              config_source: 3,
            },
            { usage: "chat_completion", config_source: 1 },
          ],
        });
      }
      if (fn === "solo_work_lite") {
        return response({
          config_info_list: [
            {
              config_name: "shared",
              usage: "chat_completion",
              config_source: 1,
              display_config: { display_name: "Shared (lite)" },
            },
            {
              config_name: "lite-only",
              usage: "chat_completion",
              config_source: 1,
              display_config: { display_name: "Lite Only" },
            },
          ],
        });
      }
      return response({ config_info_list: [] });
    },
  });

  const models = await traeModels.list({ resource: accountResource() }, ctx);
  assertEquals(calls.length, 6);
  assertEquals(
    calls[5].url,
    "https://trae-api-cn.mchost.guru/api/ide/v1/batch_get_detail_param",
  );
  assertEquals(calls.map((call) => call.method), Array(6).fill("POST"));
  assertEquals(
    calls.map((call) => JSON.parse(call.body)["function"]).slice(0, 5),
    [
      "solo_work_remote",
      "solo_work_lite",
      "solo_agent_remote",
      "chat_v3",
      "solo_coder",
    ],
  );
  assertEquals(JSON.parse(calls[0].body), {
    function: "solo_work_remote",
    config_names: null,
    need_prompt: false,
    current_config_info: null,
    poly_prompt: true,
    mode_type: null,
    agent_type: null,
  });

  const headers = calls[0].headers;
  assertEquals(headers["authorization"], "Cloud-IDE-JWT fake-token");
  assertEquals(headers["x-ide-token"], "fake-token");
  assertEquals(headers["x-cloudide-token"], "fake-token");
  assertEquals(headers["x-uid"], "user-1");
  assertEquals(headers["x-app-id"], "6eefa01c-1036-4c7e-9ca5-d891f63bfcd8");
  assertEquals(headers["x-machine-id"], "machine-1");
  assertEquals(headers["x-device-id"], "device-1");
  assertEquals(headers["x-device-type"], DEVICE_TYPE);
  assertEquals(headers["x-app-version"], "0.1.69");
  assertEquals(headers["x-ide-version"], "0.1.69");
  assertEquals(headers["x-app-version-code"], "20260917");
  assertEquals(headers["x-ide-version-code"], "20260917");
  assertEquals(headers["x-ide-version-type"], "stable");
  assertEquals(headers["request-traffic-type"], "prod");
  assertEquals(headers["content-type"], "application/json");
  assertEquals(headers["user-agent"], "Trae/0.1.69");
  assert(
    typeof headers["x-request-id"] === "string" &&
      headers["x-request-id"].length > 0,
  );
  assertEquals(headers["x-trae-request-id"], headers["x-request-id"]);

  assertEquals(models, [
    {
      id: "glm-5.3",
      displayName: "GLM-5.3",
      maxOutputTokens: 8192,
      privateData: { function: "solo_work_remote", contextTokens: null },
    },
    {
      id: "shared",
      displayName: "Shared (remote)",
      privateData: { function: "solo_work_remote", contextTokens: null },
    },
    {
      id: "lite-only",
      displayName: "Lite Only",
      privateData: { function: "solo_work_lite", contextTokens: null },
    },
  ]);
});

Deno.test("models.list 对全失败、空目录与部分失败给出确定结果", async () => {
  const allFailed = await traeModels.list(
    {
      resource: accountResource(accountPrivateData(account), "trae-all-failed"),
    },
    context({
      fetch: (url) =>
        url.includes("/api/remote/v1/models")
          ? response({ data: { list: [] } })
          : response("upstream boom", 500),
    }),
  ).then(() => null, (cause: unknown) => cause);
  assert(allFailed instanceof Error);
  assert(allFailed.message.includes("solo_work_remote"), allFailed.message);
  assert(allFailed.message.includes("upstream boom"), allFailed.message);

  const empty = await traeModels.list(
    { resource: accountResource(accountPrivateData(account), "trae-empty") },
    context({ fetch: () => response({ config_info_list: [] }) }),
  ).then(() => null, (cause: unknown) => cause);
  assert(empty instanceof Error);
  assert(empty.message.includes("no models"), empty.message);

  const partial = await traeModels.list(
    { resource: accountResource(accountPrivateData(account), "trae-partial") },
    context({
      fetch: (_url, init) => {
        if (Array.isArray(JSON.parse(init?.body ?? "{}")["functions"])) {
          return response({ function_configs: [] });
        }
        const fn = JSON.parse(init?.body ?? "{}")["function"];
        if (fn === "solo_work_remote") return response("down", 502);
        if (fn === "chat_v3") {
          return response({
            config_info_list: [{
              config_name: "qwen3.8-flash",
              usage: "chat_completion",
              config_source: 1,
              display_config: { display_name: "Qwen 3.8 Flash" },
            }],
          });
        }
        return response({ config_info_list: [] });
      },
    }),
  );
  assertEquals(partial, [{
    id: "qwen3.8-flash",
    displayName: "Qwen 3.8 Flash",
    privateData: { function: "chat_v3", contextTokens: null },
  }]);
});

// Resources

Deno.test("批量导出格式导入恢复设备身份与档位缓存", async () => {
  const exported = accountPrivateData({
    ...account,
    planType: "PRO",
    credit: {
      usedCount: 651,
      remainingCount: 899,
      totalCount: 1_550,
      updatedAtMs: 1,
    },
  });
  const imported = await credentialImport.parse([
    {
      name: "trae.json",
      content: JSON.stringify({
        accounts: [exported, { ...exported, access_token: "" }],
      }),
    },
    { name: "broken.json", content: "not json" },
  ], context({}));

  assertEquals(imported.resources, [{
    key: "trae-cn:user-1",
    privateData: exported,
  }]);
  assertEquals(imported.warnings, [
    "trae.json: account 2 is invalid: Trae account credential or device identity is incomplete",
    "broken.json: not valid JSON",
  ]);
});

Deno.test("refreshAccount 轮换令牌并解析档位与积分", async () => {
  const resource = snapshot(
    "trae-account",
    "user-1",
    expiringAccount,
    "trae-refresh",
  );
  assert(accountExpiring({
    accessToken: "token-old",
    refreshToken: "refresh-1",
    userId: "user-1",
    displayName: null,
    machineId: "machine-1",
    deviceId: "device-1",
    accessExpiresAtMs: Date.now() - 1_000,
    refreshExpiresAtMs: Date.now() + 1_000,
    planType: null,
    credit: null,
  }));
  let exchangeBody = "";
  let payAuthorization = "";
  const patch = await refreshAccount(
    resource,
    context({
      fetch: (url, init) => {
        if (url.includes("ExchangeToken")) {
          exchangeBody = init?.body ?? "";
          return response({ Result: { Token: "token-new" } });
        }
        payAuthorization = init?.headers?.["authorization"] ?? "";
        if (url.endsWith("/trae/api/v2/pay/ide_user_pay_status")) {
          return response({ user_pay_identity_str: "Pro" });
        }
        if (url.endsWith("/trae/api/v2/pay/ide_user_ent_usage")) {
          return response({
            usage_summary: { total_amount: 1_550, consumed_amount: 651.12 },
            user_entitlement_pack_list: [{
              entitlement_base_info: { product_type: 1 },
            }],
          });
        }
        throw new Error(`unexpected URL ${url}`);
      },
    }),
  );
  assert(exchangeBody.includes('"RefreshToken":"refresh-1"'));
  assert(exchangeBody.includes('"ClientSecret":"-"'));
  assertEquals(payAuthorization, "Cloud-IDE-JWT token-new");
  assert(
    patch.privateData !== null && typeof patch.privateData === "object" &&
      !Array.isArray(patch.privateData),
  );
  assertEquals(patch.privateData.access_token, "token-new");
  assertEquals(patch.privateData.refresh_token, "refresh-1");
  assertEquals(
    patch.privateData.refresh_expires_at_ms,
    expiringAccount.refresh_expires_at_ms,
  );
  assertEquals(patch.privateData.plan_type, "PRO");
  const credit = patch.privateData.credit;
  assert(
    credit !== null && typeof credit === "object" && !Array.isArray(credit),
  );
  assertEquals(credit.usedCount, 651);
  assertEquals(credit.remainingCount, 899);
  assertEquals(credit.totalCount, 1_550);
  assert(typeof credit.updatedAtMs === "number");
  assertEquals(patch.state, { status: "ready" });
});

Deno.test("refreshAccount 对未临期凭证只刷新档位与积分", async () => {
  const resource = snapshot(
    "trae-account",
    "user-1",
    accountPrivateData(account),
    "trae-usage-only",
  );
  const patch = await refreshAccount(
    resource,
    context({
      fetch: (url) => {
        if (url.endsWith("/trae/api/v2/pay/ide_user_pay_status")) {
          return response({ user_pay_identity_str: "Ultra" });
        }
        if (url.endsWith("/trae/api/v2/pay/ide_user_ent_usage")) {
          return response({
            user_entitlement_pack_list: [{
              entitlement_base_info: {
                product_type: 6,
                quota: { credits_limit: 500 },
              },
              usage: { credits_amount: 120 },
            }, {
              entitlement_base_info: {
                product_type: 3,
                quota: { credits_limit: 100 },
              },
              usage: { credits_amount: 100 },
            }],
          });
        }
        throw new Error(`unexpected URL ${url}`);
      },
    }),
  );
  assert(patch.privateData !== null && typeof patch.privateData === "object" && !Array.isArray(patch.privateData));
  assertEquals(patch.privateData.plan_type, "ULTRA");
  const credit = patch.privateData.credit;
  assert(
    credit !== null && typeof credit === "object" && !Array.isArray(credit),
  );
  assertEquals(credit.usedCount, 220);
  assertEquals(credit.remainingCount, 380);
  assertEquals(credit.totalCount, 600);
  assertEquals(patch.state, { status: "ready" });
});

Deno.test("refreshAccount 在 pay 接口拒绝时标记凭证失效", async () => {
  const resource = snapshot(
    "trae-account",
    "user-1",
    accountPrivateData(account),
    "trae-pay-rejected",
  );
  const patch = await refreshAccount(
    resource,
    context({ fetch: () => response("denied", 401) }),
  );
  assertEquals(patch.state, {
    status: "invalid",
    message: "Trae authorization expired; sign in again",
  });
});

Deno.test("parsePlanType 优先官方档位名,planFromPacks 按产品类型反推", () => {
  assertEquals(parsePlanType({ user_pay_identity_str: "Pro+" }), "PRO+");
  assertEquals(parsePlanType({ data: { userPayIdentityStr: "Free" } }), "FREE");
  assertEquals(parsePlanType({ user_pay_identity: 0 }), "FREE");
  assertEquals(parsePlanType({ user_pay_identity: 7 }), null);
  assertEquals(parsePlanType({}), null);
  assertEquals(
    planFromPacks({
      user_entitlement_pack_list: [
        { entitlement_base_info: { product_type: 8 } },
        { entitlement_base_info: { product_type: 4 } },
        { entitlement_base_info: { product_type: 6 } },
      ],
    }),
    "ULTRA",
  );
  assertEquals(
    planFromPacks({
      data: {
        userEntitlementPackList: [
          { entitlement_base_info: { productType: 9 } },
        ],
      },
    }),
    "PRO",
  );
  assertEquals(planFromPacks({ user_entitlement_pack_list: [] }), null);
});

Deno.test("parseCreditUsage 优先 usage_summary,缺失时合计权益包", () => {
  assertEquals(
    parseCreditUsage({
      usage_summary: { total_amount: 1_550, consumed_amount: 651.12 },
    }, 1),
    {
      usedCount: 651,
      remainingCount: 899,
      totalCount: 1_550,
      updatedAtMs: 1,
    },
  );
  assertEquals(
    parseCreditUsage({
      data: {
        user_entitlement_pack_list: [{
          entitlement_base_info: {
            quota: { credits_limit: 500 },
          },
          usage: { credits_amount: 120.4 },
        }, {
          entitlement_base_info: {
            product_extra: { package_extra: { quota: { credits_limit: 300 } } },
          },
          usage: { credits_amount: 50 },
        }],
      },
    }, 2),
    {
      usedCount: 170,
      remainingCount: 630,
      totalCount: 800,
      updatedAtMs: 2,
    },
  );
  assertEquals(parseCreditUsage({}), null);
});

Deno.test("presentAccount 投影档位徽章与已用/剩余积分", () => {
  const view = presentAccount(snapshot(
    "trae-account",
    "user-1",
    accountPrivateData({
      ...account,
      planType: "PRO",
      credit: {
        usedCount: 651,
        remainingCount: 899,
        totalCount: 1_550,
        updatedAtMs: 1,
      },
    }),
    "trae-view",
  ));
  assertEquals(view.displayName, "user-1");
  assertEquals(view.tier, "PRO");
  assertEquals(view.metrics, [
    {
      id: "credits-used",
      label: { "en-US": "Credits used", "zh-CN": "已用积分" },
      unit: "count",
      value: 651,
    },
    {
      id: "credits-remaining",
      label: { "en-US": "Credits remaining", "zh-CN": "剩余积分" },
      unit: "count",
      value: 899,
    },
  ]);
});

Deno.test("models.list 在查询目录前轮换临期凭证", async () => {
  let refreshCalls = 0;
  const directoryTokens: string[] = [];
  const models = await traeModels.list(
    {
      resource: snapshot(
        "trae-account",
        "user-1",
        expiringAccount,
        "trae-model-refresh",
      ),
    },
    context({
      fetch: (url, init) => {
        if (url.includes("ExchangeToken")) {
          refreshCalls++;
          return response({
            Result: { Token: "token-new", TokenExpireAt: 2_000_000_000 },
          });
        }
        if (url.includes("/api/remote/v1/models")) {
          directoryTokens.push(init?.headers?.["authorization"] ?? "");
          return response({ data: { list: [] } });
        }
        if (url.includes("batch_get_detail_param")) {
          return response({ function_configs: [] });
        }
        directoryTokens.push(init?.headers?.["authorization"] ?? "");
        return response({
          config_info_list: [{
            config_name: "model-1",
            usage: "chat_completion",
            config_source: 1,
            display_config: { display_name: "Model One" },
          }],
        });
      },
    }),
  );
  assertEquals(refreshCalls, 1);
  assertEquals(directoryTokens, Array(6).fill("Cloud-IDE-JWT token-new"));
  assertEquals(models[0].privateData, {
    access_token: "token-new",
    refresh_token: "refresh-1",
    user_id: "user-1",
    display_name: null,
    machine_id: "machine-1",
    device_id: "device-1",
    access_expires_at_ms: 2_000_000_000_000,
    refresh_expires_at_ms: expiringAccount.refresh_expires_at_ms,
    plan_type: null,
    credit: null,
    function: "solo_work_remote",
    contextTokens: null,
  });
});

Deno.test("并发预轮换共享一次刷新,两边都持久化,opaque 令牌按 JWT exp 比较", async () => {
  const resource = snapshot(
    "trae-account",
    "user-1",
    expiringAccount,
    "trae-concurrent",
  );
  let refreshCalls = 0;
  let releaseRefresh: (() => void) | undefined;
  const gate = new Promise<void>((resolve) => releaseRefresh = resolve);
  const ctx: PluginContext = context({
    fetch: async () => {
      refreshCalls++;
      await gate;
      return response({
        Result: { Token: "token-new", TokenExpireAt: 2_000_000_000 },
      });
    },
    stream: (_url, init) => {
      assertEquals(init?.headers?.["authorization"], "Cloud-IDE-JWT token-new");
      return streamResponse([
        "event: output",
        'data: {"response":"ok"}',
        "",
        "event: done",
        'data: {"finish_reason":"stop"}',
        "",
      ]);
    },
  });
  const input = {
    model: { id: "model-1", displayName: "Model", privateData: {} },
    resource,
    request: request(),
  };
  const first = traeProvider.invoke(input, { emit: () => {} }, ctx);
  const second = traeProvider.invoke(input, { emit: () => {} }, ctx);
  while (refreshCalls === 0) {
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  releaseRefresh?.();
  for (const result of await Promise.all([first, second])) {
    assertEquals(result.status, "completed");
    assert(result.status === "completed" && result.patch !== undefined);
    assertEquals(result.patch.privateData, {
      access_token: "token-new",
      refresh_token: "refresh-1",
      user_id: "user-1",
      display_name: null,
      machine_id: "machine-1",
      device_id: "device-1",
      access_expires_at_ms: 2_000_000_000_000,
      refresh_expires_at_ms: expiringAccount.refresh_expires_at_ms,
      plan_type: null,
      credit: null,
    });
  }
  assertEquals(refreshCalls, 1);

  const data: AccountData = {
    accessToken: jwt({ sub: "user-1", exp: 2_000_000_000 }),
    refreshToken: "refresh-1",
    userId: "user-1",
    displayName: null,
    machineId: "machine-1",
    deviceId: "device-1",
    accessExpiresAtMs: 2_000_000_000_000,
    refreshExpiresAtMs: null,
    planType: null,
    credit: null,
  };
  let calls = 0;
  const refreshContext = context({
    fetch: () => {
      calls++;
      return response({ Result: { Token: "token-new" } });
    },
  });
  const next = await sharedRefreshAccessToken(
    "trae-opaque",
    data,
    refreshContext,
  );
  assert(next !== null);
  const same = await refreshAccessToken(next, refreshContext);
  assertEquals(same?.accessToken, "token-new");
  assertEquals(calls, 2);
  assert(
    !accountExpiring({
      ...data,
      accessToken: "opaque-token",
      accessExpiresAtMs: null,
    }),
  );
});

// Requests

Deno.test("请求投影指令、消息、工具与思考档位", async () => {
  let capturedUrl = "";
  let capturedInit: {
    purpose?: string;
    method?: string;
    headers?: Record<string, string>;
    body?: string;
  } = {};
  const ctx = context({
    stream: (url, init) => {
      capturedUrl = url;
      capturedInit = init as typeof capturedInit;
      return streamResponse([
        `event:output`,
        `data:{"response":"hello"}`,
        ``,
        `event:token_usage`,
        `data:{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}`,
        ``,
        `event:done`,
        `data:{"finish_reason":"stop"}`,
        ``,
      ]);
    },
  });
  const req: LlmRequest = {
    instructions: "Be terse.",
    messages: [
      {
        role: "user",
        content: [
          { type: "text", text: "look" },
          { type: "image", mediaType: "image/png", dataBase64: "QUJD" },
        ],
      },
      {
        role: "assistant",
        text: "done",
        thinking: "",
        replayState: null,
        toolCalls: [{
          index: 0,
          callId: "call-1",
          name: "read_file",
          arguments: { path: "/a" },
        }],
      },
      {
        role: "tool",
        callId: "call-1",
        name: "read_file",
        content: "file body",
        isError: false,
        parts: [],
      },
      { role: "user", content: [{ type: "text", text: "next" }] },
    ],
    tools: [{
      name: "read_file",
      description: "Read a file",
      parameters: { type: "object", properties: { path: { type: "string" } } },
    }],
    reasoning: { enabled: true, effort: "xhigh" },
    latency: "fast",
    maxOutputTokens: 4096,
    cacheKey: null,
  };
  const { events, output } = collect();
  await streamTraeChat({ model, request: req, account }, output, ctx);

  assertEquals(
    capturedUrl,
    "https://trae-api-cn.mchost.guru/api/agent/v3/llm_utils_chat",
  );
  assertEquals(capturedInit.purpose, "model");
  assertEquals(capturedInit.method, "POST");
  assertEquals(
    capturedInit.headers?.["authorization"],
    "Cloud-IDE-JWT fake-token",
  );
  assertEquals(capturedInit.headers?.["accept"], "text/event-stream");

  const body = JSON.parse(capturedInit.body ?? "");
  assertEquals(body["model"], "glm-5.3");
  assertEquals(body["config_name"], "glm-5.3");
  assertEquals(body["function"], "solo_work_remote");
  assertEquals(body["stream"], true);
  assertEquals(body["reasoning_effort"], "extra_high");
  assert(!("max_tokens" in body), "max_tokens must not be sent");
  assertEquals(body["messages"], [
    { role: "system", content: [{ type: "text", text: "Be terse." }] },
    {
      role: "user",
      content: [
        { type: "text", text: "look" },
        { type: "image_url", image_url: { url: "data:image/png;base64,QUJD" } },
      ],
    },
    {
      role: "assistant",
      content: [{ type: "text", text: "done" }],
      tool_calls: [{
        id: "call-1",
        callId: "call-1",
        type: "function",
        function_call: {
          name: "read_file",
          arguments: JSON.stringify({ path: "/a" }),
        },
      }],
    },
    { role: "tool", tool_call_id: "call-1", content: "file body" },
    { role: "user", content: [{ type: "text", text: "next" }] },
  ]);
  assertEquals(body["tools"], [{
    type: "function",
    function: {
      name: "read_file",
      description: "Read a file",
      parameters: JSON.stringify({
        type: "object",
        properties: { path: { type: "string" } },
      }),
    },
  }]);
  assertEquals(events, [
    { type: "text-start" },
    { type: "text-delta", text: "hello" },
    { type: "text-end" },
    {
      type: "usage",
      usage: {
        inputTokens: 3,
        outputTokens: 2,
        totalTokens: 5,
        cacheReadTokens: null,
        cacheWriteTokens: null,
        reasoningTokens: null,
      },
    },
    { type: "done", reason: "stop" },
  ]);
});

Deno.test("思考档位映射为 Trae 线名,禁用时省略,缺配置时用默认 function", async () => {
  const cases: [string, string | null][] = [
    ["low", "light"],
    ["medium", "medium"],
    ["high", "high"],
    ["xhigh", "extra_high"],
    ["max", "max"],
    ["minimal", null],
  ];
  for (const [effort, wire] of cases) {
    let body = "";
    const ctx = context({
      stream: (_url, init) => {
        body = init?.body ?? "";
        return streamResponse([
          `data:{"response":"ok"}`,
          ``,
          `event:done`,
          `data:{}`,
          ``,
        ]);
      },
    });
    const { output } = collect();
    await streamTraeChat(
      {
        model,
        request: { ...request(), reasoning: { enabled: true, effort } },
        account,
      },
      output,
      ctx,
    );
    const parsed = JSON.parse(body);
    if (wire === null) {
      assert(
        !("reasoning_effort" in parsed),
        `effort ${effort} must be omitted`,
      );
    } else {
      assertEquals(parsed["reasoning_effort"], wire);
    }
  }

  let body = "";
  const ctx = context({
    stream: (_url, init) => {
      body = init?.body ?? "";
      return streamResponse([
        `data:{"response":"ok"}`,
        ``,
        `event:done`,
        `data:{}`,
        ``,
      ]);
    },
  });
  const bare: ModelSnapshot = { id: "kimi-k2.5", displayName: "Kimi" };
  const { output } = collect();
  await streamTraeChat(
    {
      model: bare,
      request: { ...request(), reasoning: { enabled: false, effort: "high" } },
      account,
    },
    output,
    ctx,
  );
  const parsed = JSON.parse(body);
  assertEquals(parsed["function"], "solo_work_lite");
  assertEquals(parsed["model"], "kimi-k2.5");
  assertEquals(parsed["config_name"], "kimi-k2.5");
  assert(!("reasoning_effort" in parsed), "disabled reasoning must be omitted");
});

// Stream

Deno.test("Trae repeated tool argument and text deltas are appended verbatim", async () => {
  const fragments = ['{"text":"', 'a', 'a', '"}'];
  const { events, output } = collect();
  await streamTraeChat({ model, request: request(), account }, output, context({
    stream: () => streamResponse([
      ...fragments.flatMap((fragment, index) => ["event:output", `data:${JSON.stringify({
        response: "a",
        reasoning_content: "a",
        tool_calls: [{ index: 0, ...(index === 0 ? { id: "call-repeat" } : {}),
          function: { ...(index === 0 ? { name: "echo" } : {}), arguments: fragment } }],
      })}`, ""]),
      "event:done", 'data:{"finish_reason":"tool_calls"}', "",
    ]),
  }));
  assertEquals(events.filter((event) => event.type === "tool-call-arguments-delta")
    .map((event) => event.delta), fragments);
  assertEquals(events.filter((event) => event.type === "text-delta")
    .map((event) => event.text).join(""), "aaaa");
  assertEquals(events.filter((event) => event.type === "thinking-delta")
    .map((event) => event.text).join(""), "aaaa");
});

Deno.test("流映射思考、文本、工具、usage 与 done", async () => {
  const ctx = context({
    stream: () =>
      streamResponse([
        `event:output`,
        `data:{"reasoning_content":"think "}`,
        ``,
        `event:output`,
        `data:{"reasoning_content":"more"}`,
        ``,
        `event:output`,
        `data:{"response":"Hello"}`,
        ``,
        `event:output`,
        `data:{"response":" world"}`,
        ``,
        `event:output`,
        `data:{"tool_calls":[{"index":0,"id":"call-9","type":"function","function_call":{"name":"run","arguments":"{\\"cmd\\":"}}]}`,
        ``,
        // function 与 function_call 都携带参数增量。
        `event:output`,
        `data:{"tool_calls":[{"index":0,"function":{"arguments":"\\"ls\\"}"}}]}`,
        ``,
        `event:token_usage`,
        `data:{"prompt_tokens":10,"completion_tokens":4,"total_tokens":14,"reasoning_tokens":2,"prompt_tokens_details":{"cached_tokens":6,"cache_write_tokens":1}}`,
        ``,
        `event:done`,
        `data:{"finish_reason":"tool_calls"}`,
        ``,
      ]),
  });
  const { events, output } = collect();
  await streamTraeChat({ model, request: request(), account }, output, ctx);
  assertEquals(events, [
    { type: "thinking-start" },
    { type: "thinking-delta", text: "think " },
    { type: "thinking-delta", text: "more" },
    { type: "thinking-end" },
    { type: "text-start" },
    { type: "text-delta", text: "Hello" },
    { type: "text-delta", text: " world" },
    { type: "text-end" },
    { type: "tool-call-start", index: 0, callId: "call-9", name: "run" },
    { type: "tool-call-arguments-delta", index: 0, delta: `{"cmd":` },
    { type: "tool-call-arguments-delta", index: 0, delta: `"ls"}` },
    { type: "tool-call-end", index: 0 },
    {
      type: "usage",
      usage: {
        inputTokens: 10,
        outputTokens: 4,
        totalTokens: 14,
        cacheReadTokens: 6,
        cacheWriteTokens: 1,
        reasoningTokens: 2,
      },
    },
    { type: "done", reason: "tool-use" },
  ]);
});

Deno.test("流解码兼容 CRLF、多行 data 与末尾未终止事件", async () => {
  const ctx = context({
    stream: () =>
      streamResponse([
        `: comment`,
        `event:output\r`,
        `data:{"response":\r`,
        `data:"hi"}\r`,
        `\r`,
        `event:done\r`,
        `data:{"finish_reason":"stop"}\r`,
      ]),
  });
  const { events, output } = collect();
  await streamTraeChat({ model, request: request(), account }, output, ctx);
  assertEquals(events, [
    { type: "text-start" },
    { type: "text-delta", text: "hi" },
    { type: "text-end" },
    { type: "done", reason: "stop" },
  ]);
});

Deno.test("无内容但有计量的流仍发出 usage 与 done", async () => {
  const ctx = context({
    stream: () =>
      streamResponse([
        `event:token_usage`,
        `data:{"prompt_tokens":1,"completion_tokens":0,"total_tokens":1}`,
        ``,
        `event:done`,
        `data:{}`,
        ``,
      ]),
  });
  const { events, output } = collect();
  await streamTraeChat({ model, request: request(), account }, output, ctx);
  assertEquals(events, [
    {
      type: "usage",
      usage: {
        inputTokens: 1,
        outputTokens: 0,
        totalTokens: 1,
        cacheReadTokens: null,
        cacheWriteTokens: null,
        reasoningTokens: null,
      },
    },
    { type: "done", reason: "stop" },
  ]);
});

Deno.test("流错误按 HTTP 与流内 code 分类,并截断超长错误", async () => {
  const auth = await failureOf(["denied"], 401);
  assert(auth instanceof TraeChatError);
  assertEquals(auth.kind, "authentication");

  const forbidden = await failureOf(["denied"], 403);
  assert(forbidden instanceof TraeChatError);
  assertEquals(forbidden.kind, "authentication");

  const limited = await streamTraeChat(
    { model, request: request(), account },
    { emit: () => {} },
    context({
      stream: () => ({
        status: 429,
        headers: { "Retry-After": "2" },
        lines: sse(["slow down"]),
      }),
    }),
  ).then(() => null, (cause: unknown) => cause);
  assert(limited instanceof TraeChatError);
  assertEquals(limited.kind, "rate-limit");
  assertEquals(limited.retryAfterMs, 2000);

  const server = await failureOf(["boom"], 500);
  assert(server instanceof TraeChatError);
  assertEquals(server.kind, "request");
  assert(server.message.includes("boom"), server.message);

  const cases: [number, string][] = [
    [4008, "quota"],
    [4011, "rate-limit"],
    [4017, "rate-limit"],
    [1005, "request"],
    [4001, "request"],
    [401, "authentication"],
    [403, "authentication"],
  ];
  for (const [code, kind] of cases) {
    const error = await failureOf([
      `event:error`,
      `data:{"code":${code},"message":"nope"}`,
      ``,
    ]);
    assert(
      error instanceof TraeChatError,
      `code ${code} must throw TraeChatError`,
    );
    assertEquals(error.kind, kind);
    assert(error.message.includes("nope"), error.message);
    assert(error.message.length <= 500);
  }

  // 未命名事件带失败码也算失败。
  const unnamed = await failureOf([`data:{"code":4008,"message":"quota"}`, ``]);
  assert(unnamed instanceof TraeChatError);
  assertEquals(unnamed.kind, "quota");

  const long = "x".repeat(600);
  const inStream = await failureOf([
    `event:error`,
    `data:{"code":4001,"message":"${long}"}`,
    ``,
  ]);
  assert(inStream instanceof TraeChatError);
  assert(
    inStream.message.length <= 500,
    `message was ${inStream.message.length} chars`,
  );
  const http = await failureOf([long], 500);
  assert(http instanceof TraeChatError);
  assert(
    http.message.length <= 500,
    `message was ${http.message.length} chars`,
  );

  const empty = await failureOf([]);
  assert(empty instanceof Error);
  assert(!(empty instanceof TraeChatError));
  assert(empty.message.includes("empty"), empty.message);
});

Deno.test("provider 把上游重试延迟与额度耗尽映射为冷却", async () => {
  const limited = await traeProvider.invoke(
    {
      model,
      resource: accountResource(accountPrivateData(account), "trae-limited"),
      request: request(),
    },
    { emit: () => {} },
    context({
      stream: () =>
        streamResponse([
          "event: error",
          'data: {"code":4017,"message":"slow down","retry_after":3}',
          "",
        ]),
    }),
  );
  assertEquals(limited.status, "resource-error");
  const limitedState = limited.status === "resource-error" ? limited.patch.state : null;
  assert(limitedState?.status === "cooling");
  assert(limitedState.retryAtMs !== undefined);
  const delay = limitedState.retryAtMs - Date.now();
  assert(delay > 0 && delay <= 3_000, `unexpected retry delay: ${delay}`);

  const quota = await traeProvider.invoke(
    {
      model,
      resource: accountResource(accountPrivateData(account), "trae-quota"),
      request: request(),
    },
    { emit: () => {} },
    context({
      stream: () =>
        streamResponse([
          "event: error",
          'data: {"code":4008,"message":"quota"}',
          "",
        ]),
    }),
  );
  assertEquals(quota.status, "resource-error");
  const quotaStateResult = quota.status === "resource-error" ? quota.patch.state : null;
  assert(quotaStateResult?.status === "cooling");
  assert(
    quotaStateResult.retryAtMs !== undefined &&
      quotaStateResult.retryAtMs > Date.now(),
  );
});

Deno.test("Trae consumption notes follow API rates and disappear when unavailable", async () => {
  const { parseRemoteModels, mergeModelDirectory } = await import("../build-in/trae-auth/models.ts");
  const directory = (rate: unknown, enable = true) => mergeModelDirectory(parseRemoteModels(JSON.stringify({
    data: { list: [{ function: "chat_v3", models: [{
      name: "model-a", display_name: "Model A",
      features: JSON.stringify({ consumption_rate: { enable, data: { rate } } }),
    }] }] },
  })), []);
  for (const rate of [0, 0.06, 0.78, 2]) {
    const models = directory(rate);
    assertEquals(await traeModels.notes!({ models }, context({})), [{
      modelId: "model-a",
      text: { "en-US": `${rate}x credit cost`, "zh-CN": `${rate}x 积分消耗` },
    }]);
  }
  for (const models of [directory("0.5"), directory(-1), directory(null), directory(1, false)]) {
    assertEquals(await traeModels.notes!({ models }, context({})), []);
  }
});
