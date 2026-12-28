import type { JsonValue } from "cursor-byok:plugin";
import type { ModelEvent } from "cursor-byok:provider";
import {
  assert,
  assertEquals,
  context,
  jwt,
  request,
  response,
  snapshot,
  streamResponse,
} from "./helpers.ts";
import { kimiDeviceOAuth } from "../build-in/kimi-auth/oauth.ts";
import { FALLBACK_MODELS, kimiModels, parseKimiModels } from "../build-in/kimi-auth/models.ts";
import { kimiProvider } from "../build-in/kimi-auth/provider.ts";
import {
  accountData,
  accountHeaders,
  accountIdentity,
  credentialDraft,
  credentialImport,
  isQuotaExhaustedError,
  parseKimiUsage,
  presentAccount,
  refreshAccessToken,
  refreshAccount,
  RESOURCE_TYPE,
  tokenExpiring,
} from "../build-in/kimi-auth/resources.ts";

const kimiSnapshot = (privateData: JsonValue, id = "kimi-resource") =>
  snapshot(RESOURCE_TYPE, "kimi:user-1", privateData, id);

Deno.test("账号身份、凭证导入与设备请求头", async () => {
  const token = jwt({ sub: "user-1", email: "person@kimi.com" });
  assertEquals(await accountIdentity(token), {
    key: "kimi:user-1",
    displayName: "person@kimi.com",
  });
  const draft = await credentialDraft({
    accessToken: token,
    refreshToken: null,
    displayName: null,
  });
  assertEquals(draft.key, "kimi:user-1");
  const view = presentAccount(kimiSnapshot(draft.privateData, "kimi-identity"));
  assert(
    !JSON.stringify(view).includes(token),
    "resource view exposed an access token",
  );
  assertEquals(view.displayName, "person@kimi.com");

  const imported = await credentialImport.parse([
    {
      name: "accounts.json",
      content: JSON.stringify({
        accounts: [
          {
            access_token: "token-1",
            refresh_token: "refresh-1",
            email: "a@kimi.com",
          },
          { access_token: "token-2", disabled: true },
        ],
      }),
    },
    { name: "broken.json", content: "{not json" },
  ], context({}));
  assertEquals(imported.warnings, ["broken.json: not valid JSON"]);
  const importedData = imported.resources[0].privateData as Record<
    string,
    unknown
  >;
  assertEquals(importedData.displayName, "a@kimi.com");

  const data = accountData(kimiSnapshot(draft.privateData, "kimi-headers"));
  const headers = accountHeaders(data, "text/event-stream");
  assertEquals(headers["authorization"], `Bearer ${token}`);
  assertEquals(headers["User-Agent"], "kimi-code-cli/2.7.3");
  assertEquals(headers["X-Msh-Platform"], "kimi_code_cli");
  assertEquals(headers["X-Msh-Version"], "2.7.3");
  assertEquals(headers["X-Msh-Device-Id"], "kimi-headers");
  assertEquals(headers["accept"], "text/event-stream");
});

Deno.test("模型发现解析 Kimi Code 列表,无权限时回退已知模型", async () => {
  const models = parseKimiModels({
    data: [
      {
        id: "kimi-for-coding",
        display_name: "K2.7 Coding",
        context_length: 262_144,
      },
      { id: "k2-thinking", supports_reasoning: true, supports_image_in: true },
      { id: "kimi-for-coding" },
    ],
  });
  assertEquals(models.map((model) => model.id), [
    "kimi-for-coding",
    "k2-thinking",
  ]);
  assertEquals(models[0].displayName, "K2.7 Coding");
  assertEquals(models[0].capabilities, { images: false });
  assertEquals(models[0].privateData, {
    thinking: false,
    contextWindowTokens: 262_144,
  });
  assertEquals(models[1].capabilities, { images: true });
  assertEquals(models[1].privateData, { thinking: true });

  const token = jwt({ sub: "user-1" });
  const draft = await credentialDraft({
    accessToken: token,
    refreshToken: null,
    displayName: null,
  });
  const fallback = await kimiModels.list(
    { resource: kimiSnapshot(draft.privateData, "kimi-models") },
    context({ fetch: () => response("{}", 401) }),
  );
  assertEquals(fallback, FALLBACK_MODELS);
});

Deno.test("用量解析读取 5 小时与月度窗口并从比例补齐计数缺失", () => {
  const live = parseKimiUsage({
    limits: [
      {
        window: { duration: 300, timeUnit: "TIME_UNIT_MINUTE" },
        detail: {
          limit: "100",
          used: "2",
          remaining: "98",
          resetTime: "2026-12-28T05:48:07.010024Z",
        },
      },
    ],
    usages: {
      limit_5h: { used_ratio: 0.0169, reset_time: "2026-12-28T05:48:06Z" },
      limit_month_total: { used_ratio: 0.024, reset_time: "2027-01-19T15:48:07Z" },
      limit_month_code: { used_ratio: 0.5, reset_time: "2027-01-19T15:48:07Z" },
    },
  });
  assertEquals(live.fiveHour, {
    remainingPercent: 98,
    resetAtMs: Date.UTC(2026, 11, 28, 5, 48, 7, 10),
  });
  assertEquals(live.monthly, {
    remainingPercent: 98,
    resetAtMs: Date.UTC(2027, 0, 19, 15, 48, 7),
  });

  // limits 没有 5 小时条目时由 usages.limit_5h 补齐;月限额取总桶 limit_month_total。
  const ratiosOnly = parseKimiUsage({
    usages: {
      limit_5h: { used_ratio: 0.4, reset_time: "2030-01-01T05:00:00Z" },
      limit_month_total: { used_ratio: "0.6", reset_time: "2030-02-01T00:00:00Z" },
      limit_month_code: { used_ratio: 0.95 },
    },
  });
  assertEquals(ratiosOnly.fiveHour, {
    remainingPercent: 60,
    resetAtMs: Date.parse("2030-01-01T05:00:00Z"),
  });
  assertEquals(ratiosOnly.monthly, {
    remainingPercent: 40,
    resetAtMs: Date.parse("2030-02-01T00:00:00Z"),
  });

  // 计数明细缺少有效余量时也回退到 limit_5h 比例。
  const counterFallback = parseKimiUsage({
    limits: [{
      window: { duration: 300, timeUnit: "TIME_UNIT_MINUTE" },
      detail: { limit: "0", remaining: "0" },
    }],
    usages: {
      limit_5h: { used_ratio: 0.25, reset_time: "2030-01-01T08:00:00Z" },
      limit_month_total: { used_ratio: 0.5 },
    },
  });
  assertEquals(counterFallback.fiveHour, {
    remainingPercent: 75,
    resetAtMs: Date.parse("2030-01-01T08:00:00Z"),
  });
  assertEquals(counterFallback.monthly, {
    remainingPercent: 50,
    resetAtMs: null,
  });
});

Deno.test("refreshAccount 轮换过期令牌、容忍额度失败并识别失效凭证", async () => {
  // 过期 JWT:先轮换令牌,再用新令牌探测;额度查询失败不影响凭证结论。
  const expired = jwt({
    sub: "user-1",
    exp: Math.floor(Date.now() / 1000) - 60,
  });
  const expiringDraft = await credentialDraft({
    accessToken: expired,
    refreshToken: "refresh-old",
    displayName: null,
  });
  const requests: Array<{ url: string; authorization: string }> = [];
  const rotated = await refreshAccount(
    kimiSnapshot(expiringDraft.privateData, "kimi-recover"),
    context({
      fetch: (url, init) => {
        const authorization = init?.headers?.authorization ?? "";
        requests.push({ url, authorization });
        if (url.endsWith("/models")) {
          return authorization === "Bearer token-new"
            ? response('{"data":[]}')
            : response("{}", 401);
        }
        if (url.endsWith("/usages")) {
          return response("{}", 500);
        }
        if (url.endsWith("/me")) {
          return response("{}", 500);
        }
        assertEquals(url, "https://auth.kimi.com/api/oauth/token");
        return response({
          access_token: "token-new",
          refresh_token: "refresh-new",
        });
      },
    }),
  );
  assertEquals(
    requests.filter((entry) => entry.url.endsWith("/models")).map((entry) => entry.authorization),
    ["Bearer token-new"],
  );
  const data = rotated.privateData as Record<string, unknown>;
  assertEquals(data.accessToken, "token-new");
  assertEquals(data.refreshToken, "refresh-new");
  assertEquals(rotated.state, undefined);

  // 凭证被拒且没有 refresh token:直接判定失效。
  const draft = await credentialDraft({
    accessToken: jwt({ sub: "user-1" }),
    refreshToken: null,
    displayName: null,
  });
  const rejected = await refreshAccount(
    kimiSnapshot(draft.privateData, "kimi-rejected-refresh"),
    context({ fetch: () => response("{}", 401) }),
  );
  assertEquals(rejected.state, {
    status: "invalid",
    message: "Kimi authorization expired; sign in again",
  });

  // 健康凭证:额度查询失败同样保持 ready,且不产生补丁。
  const usageFailure = await refreshAccount(
    kimiSnapshot(draft.privateData, "kimi-usage-failure"),
    context({
      fetch: (url) => url.endsWith("/models") ? response('{"data":[]}') : response("boom", 500),
    }),
  );
  assertEquals(usageFailure.state, { status: "ready" });
  assertEquals(usageFailure.privateData, undefined);
});

Deno.test("refreshAccount 未临期不轮换令牌,仍刷新额度", async () => {
  const token = jwt({
    sub: "user-1",
    exp: Math.floor((Date.now() + 60 * 60_000) / 1000),
  });
  const draft = await credentialDraft({
    accessToken: token,
    refreshToken: "refresh-old",
    displayName: null,
  });
  const calls: string[] = [];
  const patch = await refreshAccount(
    kimiSnapshot(draft.privateData, "kimi-refresh-not-expiring"),
    context({
      fetch: (url) => {
        calls.push(url);
        assert(!url.endsWith("/oauth/token"));
        if (url.endsWith("/models")) return response('{"data":[]}');
        if (url.endsWith("/usages")) return response({ usages: [] });
        assertEquals(url, "https://api.kimi.com/coding/v1/me");
        return response({ data: { user_level_name: "Allegro" } });
      },
    }),
  );
  assertEquals(calls, [
    "https://api.kimi.com/coding/v1/models",
    "https://api.kimi.com/coding/v1/usages",
    "https://api.kimi.com/coding/v1/me",
  ]);
  const data = patch.privateData as Record<string, unknown>;
  assertEquals(data.accessToken, token);
  assertEquals(data.refreshToken, "refresh-old");
});

Deno.test("refreshAccount 保存月度额度、按月重置时间冷却并投影指标", async () => {
  const draft = await credentialDraft({
    accessToken: jwt({ sub: "user-1" }),
    refreshToken: null,
    displayName: null,
  });
  const now = Date.now();
  const monthlyReset = now + 20 * 86_400_000;
  const fiveHourReset = now + 3_600_000;
  const usageBody = (monthRatio: number, fiveHourRatio: number) => ({
    limits: [{
      window: { duration: 300, timeUnit: "TIME_UNIT_MINUTE" },
      detail: {
        limit: "100",
        remaining: String(Math.round(100 * (1 - fiveHourRatio))),
        resetTime: new Date(fiveHourReset).toISOString(),
      },
    }],
    usages: {
      limit_month_total: { used_ratio: monthRatio, reset_time: new Date(monthlyReset).toISOString() },
    },
  });
  const runRefresh = async (body: unknown, id: string) =>
    refreshAccount(
      kimiSnapshot(draft.privateData, id),
      context({
        fetch: (url) => {
          if (url.endsWith("/models")) return response('{"data":[]}');
          if (url.endsWith("/me")) return response({ user_level_name: "Allegretto" });
          assertEquals(url, "https://api.kimi.com/coding/v1/usages");
          return response(body);
        },
      }),
    );

  const patch = await runRefresh(usageBody(1, 0.75), "kimi-monthly-cooling");
  assertEquals(patch.state, {
    status: "cooling",
    retryAtMs: monthlyReset,
    message: "Kimi quota is exhausted",
  });
  const saved = (patch.privateData as Record<string, unknown>).quota as Record<
    string,
    unknown
  >;
  assertEquals(saved.monthly, {
    remainingPercent: 0,
    resetAtMs: monthlyReset,
  });
  assertEquals(saved.fiveHour, {
    remainingPercent: 25,
    resetAtMs: fiveHourReset,
  });

  const view = presentAccount(
    kimiSnapshot(patch.privateData as JsonValue, "kimi-monthly-view"),
  );
  assertEquals(view.tier, "ALLEGRETTO");
  assertEquals(view.metrics, [
    {
      id: "five-hour",
      label: { "en-US": "5-hour window", "zh-CN": "5 小时窗口" },
      unit: "percent",
      value: 25,
      resetAtMs: fiveHourReset,
    },
    {
      id: "monthly",
      label: { "en-US": "Monthly quota", "zh-CN": "月额度" },
      unit: "percent",
      value: 0,
      resetAtMs: monthlyReset,
    },
  ]);

  // 5 小时与月度同时耗尽时冷却到最晚的重置时间。
  const bothExhausted = await runRefresh(usageBody(1, 1), "kimi-both-cooling");
  assertEquals(bothExhausted.state, {
    status: "cooling",
    retryAtMs: monthlyReset,
    message: "Kimi quota is exhausted",
  });

  // 月度与 5 小时窗口均有剩余时保持可用。
  const healthy = await runRefresh(usageBody(0.1, 0.75), "kimi-monthly-ready");
  assertEquals(healthy.state, { status: "ready" });

  const bare = presentAccount(
    kimiSnapshot(draft.privateData, "kimi-bare-view"),
  );
  assertEquals(bare.metrics, undefined);
});

Deno.test("refreshAccessToken 轮换或拒绝刷新授予,tokenExpiring 跟随 JWT exp", async () => {
  const draft = await credentialDraft({
    accessToken: jwt({ sub: "user-1" }),
    refreshToken: "refresh-old",
    displayName: null,
  });
  let requestedBody = "";
  const refreshed = await refreshAccessToken(
    accountData(kimiSnapshot(draft.privateData, "kimi-refresh")),
    context({
      fetch: (url, init) => {
        assertEquals(url, "https://auth.kimi.com/api/oauth/token");
        requestedBody = init?.body ?? "";
        return response({
          access_token: "token-new",
          refresh_token: "refresh-new",
        });
      },
    }),
  );
  assert(
    requestedBody.includes("grant_type=refresh_token"),
    "must use the refresh_token grant",
  );
  assert(
    requestedBody.includes("client_id=17e5f671-d194-4dfb-9706-5516cb48c098"),
    "must send the official Kimi Code client id",
  );
  assert(
    requestedBody.includes("refresh_token=refresh-old"),
    "must send the stored refresh token",
  );
  assertEquals(refreshed?.accessToken, "token-new");
  assertEquals(refreshed?.refreshToken, "refresh-new");

  const rejected = await refreshAccessToken(
    accountData(kimiSnapshot(draft.privateData, "kimi-refresh-rejected")),
    context({ fetch: () => response("{}", 401) }),
  );
  assertEquals(rejected, null);

  const now = 1_800_000_000_000;
  const data = async (payload: Record<string, unknown>) =>
    accountData(kimiSnapshot(
      (await credentialDraft({
        accessToken: jwt(payload),
        refreshToken: null,
        displayName: null,
      })).privateData,
      `kimi-exp-${String(payload.exp ?? "none")}`,
    ));
  assert(
    !tokenExpiring(await data({ sub: "user-1" }), now),
    "missing exp never expires",
  );
  assert(
    tokenExpiring(await data({ sub: "user-1", exp: now / 1000 - 10 }), now),
  );
  assert(
    tokenExpiring(
      await data({ sub: "user-1", exp: (now + 30_000) / 1000 }),
      now,
    ),
    "within the 10-minute skew counts as expiring",
  );
  assert(
    !tokenExpiring(
      await data({ sub: "user-1", exp: (now + 11 * 60_000) / 1000 }),
      now,
    ),
  );
});

Deno.test("invoke 透传 high、max 与禁用 reasoning,不启用 service_tier", async () => {
  const draft = await credentialDraft({
    accessToken: jwt({ sub: "user-1" }),
    refreshToken: null,
    displayName: null,
  });
  const bodies: Record<string, unknown>[] = [];
  const cases = [
    { reasoning: { enabled: true, effort: "high" }, expected: { summary: "auto", effort: "high" } },
    { reasoning: { enabled: true, effort: "max" }, expected: { summary: "auto", effort: "max" } },
    { reasoning: { enabled: false, effort: null }, expected: undefined },
  ] as const;
  for (const [index, testCase] of cases.entries()) {
    const input = request();
    input.reasoning = testCase.reasoning;
    const result = await kimiProvider.invoke(
      {
        model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
        resource: kimiSnapshot(draft.privateData, `kimi-reasoning-${index}`),
        request: input,
      },
      { emit: () => {} },
      context({
        stream: (_url, init) => {
          bodies.push(JSON.parse(init?.body ?? "null") as Record<string, unknown>);
          return streamResponse([
            'data: {"type":"response.completed","response":{"usage":{"input_tokens":1,"output_tokens":1}}}',
          ]);
        },
      }),
    );
    assertEquals(result, { status: "completed" });
    assertEquals(bodies[index].reasoning, testCase.expected);
    assert(!("service_tier" in bodies[index]), "Kimi latency remains standard");
  }
});

Deno.test("invoke 流式输出文本并逐 item 对账终态", async () => {
  const draft = await credentialDraft({
    accessToken: jwt({ sub: "user-1" }),
    refreshToken: null,
    displayName: null,
  });
  let requestBody = "";
  const events: ModelEvent[] = [];
  const textResult = await kimiProvider.invoke(
    {
      model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
      resource: kimiSnapshot(draft.privateData, "kimi-text"),
      request: request(),
    },
    { emit: (event) => events.push(event) },
    context({
      stream: (url, init) => {
        assertEquals(url, "https://api.kimi.com/coding/v1/responses");
        requestBody = init?.body ?? "";
        return streamResponse([
          'data: {"type":"response.output_text.delta","output_index":0,"delta":"Hel"}',
          'data: {"type":"response.output_text.delta","output_index":0,"delta":"lo"}',
          'data: {"type":"response.output_text.done","output_index":0,"text":"Hello"}',
          'data: {"type":"response.completed","response":{"usage":{"input_tokens":10,"output_tokens":2}}}',
        ]);
      },
    }),
  );
  assertEquals(textResult, { status: "completed" });
  const body = JSON.parse(requestBody) as Record<string, unknown>;
  assertEquals(body.model, "kimi-for-coding");
  assertEquals(body.stream, true);
  assertEquals(body.reasoning, { summary: "auto", effort: "medium" });
  assert(
    !("service_tier" in body),
    "Kimi Code endpoint receives no service_tier",
  );
  assertEquals(body.input, [{
    type: "message",
    role: "user",
    content: [{ type: "input_text", text: "hi" }],
  }]);
  assertEquals(body.include, ["reasoning.encrypted_content"]);
  assertEquals(body.store, false);
  assertEquals(body.max_output_tokens, 32_000);
  assertEquals(body.prompt_cache_key, "conversation-1");
  assertEquals(events, [
    { type: "text-start" },
    { type: "text-delta", text: "Hel" },
    { type: "text-delta", text: "lo" },
    { type: "text-end" },
    {
      type: "usage",
      usage: {
        inputTokens: 10,
        outputTokens: 2,
        totalTokens: null,
        cacheReadTokens: null,
        cacheWriteTokens: null,
        reasoningTokens: null,
      },
    },
    { type: "done", reason: "stop" },
  ]);

  // 中继只发终态:第 2 个文本 item 的终态必须整段补发,不能拿全流文本当基线。
  const reconciled: ModelEvent[] = [];
  const reconciledResult = await kimiProvider.invoke(
    {
      model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
      resource: kimiSnapshot(draft.privateData, "kimi-reconcile"),
      request: request(),
    },
    { emit: (event) => reconciled.push(event) },
    context({
      stream: () =>
        streamResponse([
          'data: {"type":"response.output_text.done","output_index":0,"text":"checking the file"}',
          'data: {"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call-1","name":"shell","arguments":""}}',
          'data: {"type":"response.function_call_arguments.delta","output_index":1,"delta":"echo hi"}',
          'data: {"type":"response.function_call_arguments.done","output_index":1,"arguments":"echo hi"}',
          'data: {"type":"response.output_item.done","output_index":1,"item":{"type":"function_call","call_id":"call-1","name":"shell","arguments":"echo hi"}}',
          'data: {"type":"response.output_item.done","output_index":2,"item":{"type":"message","content":[{"type":"output_text","text":"the file looks fine"}]}}',
          'data: {"type":"response.completed","response":{"usage":{"input_tokens":10,"output_tokens":2}}}',
        ]),
    }),
  );
  assertEquals(reconciledResult, { status: "completed" });
  assertEquals(reconciled, [
    { type: "text-start" },
    { type: "text-delta", text: "checking the file" },
    { type: "text-end" },
    { type: "tool-call-start", index: 1, callId: "call-1", name: "shell" },
    { type: "tool-call-arguments-delta", index: 1, delta: "echo hi" },
    { type: "tool-call-end", index: 1 },
    { type: "text-start" },
    { type: "text-delta", text: "the file looks fine" },
    { type: "text-end" },
    {
      type: "usage",
      usage: {
        inputTokens: 10,
        outputTokens: 2,
        totalTokens: null,
        cacheReadTokens: null,
        cacheWriteTokens: null,
        reasoningTokens: null,
      },
    },
    { type: "done", reason: "tool-use" },
  ]);
});

Deno.test("invoke 将 429 与 403 月限额耗尽映射为冷却,401 与普通 403 映射为失效", async () => {
  const draft = await credentialDraft({
    accessToken: jwt({ sub: "user-1", exp: Math.floor(Date.now() / 1000) + 3600 }),
    refreshToken: "refresh-keep",
    displayName: null,
  });
  const now = Date.now();
  const fiveHourReset = new Date(now + 2 * 3_600_000).toISOString();
  const monthlyReset = new Date(now + 18 * 86_400_000).toISOString();

  const throttled = await kimiProvider.invoke(
    {
      model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
      resource: kimiSnapshot(draft.privateData, "kimi-429"),
      request: request(),
    },
    { emit: () => {} },
    context({
      fetch: (url) => {
        if (url.endsWith("/usages")) {
          return response({
            usages: {
              limit_5h: { used_ratio: 1, reset_time: fiveHourReset },
              limit_month_total: { used_ratio: 0.4, reset_time: monthlyReset },
            },
          });
        }
        if (url.endsWith("/me")) return response({ user_level_name: "Allegretto" });
        throw new Error(`unexpected fetch: ${url}`);
      },
      stream: () => streamResponse(['{"error":"rate limit exceeded"}'], 429),
    }),
  );
  assert(
    throttled.status === "resource-error",
    `expected resource-error, received ${throttled.status}`,
  );
  assertEquals(throttled.patch.state, {
    status: "cooling",
    retryAtMs: Date.parse(fiveHourReset),
    message: "Kimi quota is exhausted",
  });

  // 官方 403 月限额耗尽:按 /usages 的月重置时间进入冷却。
  const monthlyExhausted = await kimiProvider.invoke(
    {
      model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
      resource: kimiSnapshot(draft.privateData, "kimi-403-monthly"),
      request: request(),
    },
    { emit: () => {} },
    context({
      fetch: (url) => {
        if (url.endsWith("/usages")) {
          return response({
            usages: {
              limit_5h: { used_ratio: 0.2, reset_time: fiveHourReset },
              limit_month_total: { used_ratio: 1, reset_time: monthlyReset },
            },
          });
        }
        if (url.endsWith("/me")) return response({ user_level_name: "Plus" });
        throw new Error(`unexpected fetch: ${url}`);
      },
      stream: () => streamResponse([
        '{"error":{"message":"You have reached your monthly usage limit","type":"exceeded_current_quota_error"}}',
      ], 403),
    }),
  );
  assert(monthlyExhausted.status === "resource-error");
  assertEquals(monthlyExhausted.patch.state, {
    status: "cooling",
    retryAtMs: Date.parse(monthlyReset),
    message: "Kimi quota is exhausted",
  });

  // /usages 查询失败时 429 回退保守冷却,不判失效。
  const fallback429 = await kimiProvider.invoke(
    {
      model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
      resource: kimiSnapshot(draft.privateData, "kimi-429-fallback"),
      request: request(),
    },
    { emit: () => {} },
    context({
      fetch: () => response("upstream down", 503),
      stream: () => streamResponse(['{"error":"rate limit exceeded"}'], 429),
    }),
  );
  assert(fallback429.status === "resource-error");
  assert(fallback429.patch.state?.status === "cooling");
  assert(
    fallback429.patch.state?.status === "cooling" &&
      (fallback429.patch.state.retryAtMs ?? 0) > Date.now(),
    "fallback cooling must carry a future retry time",
  );

  const invalid = await kimiProvider.invoke(
    {
      model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
      resource: kimiSnapshot(draft.privateData, "kimi-401"),
      request: request(),
    },
    { emit: () => {} },
    context({
      fetch: () => response({ access_token: "tok", refresh_token: "ref" }),
      stream: () => streamResponse(['{"error":"unauthorized"}'], 401),
    }),
  );
  assert(invalid.status === "resource-error");
  assertEquals(invalid.patch.state?.status, "invalid");

  // 权限拒绝(403 permission_denied)按凭证失效处理。
  const noRefreshData = {
    ...(draft.privateData as Record<string, unknown>),
    refreshToken: null,
  } as JsonValue;
  const plain403 = await kimiProvider.invoke(
    {
      model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
      resource: kimiSnapshot(noRefreshData, "kimi-403-auth"),
      request: request(),
    },
    { emit: () => {} },
    context({
      stream: () => streamResponse(['{"error":{"message":"access denied","type":"permission_denied_error"}}'], 403),
    }),
  );
  assert(plain403.status === "resource-error");
  assertEquals(plain403.patch.state?.status, "invalid");
});

Deno.test("isQuotaExhaustedError 识别 429 与官方 403 月限额信号", () => {
  assert(isQuotaExhaustedError(429, '{"error":"rate limit exceeded"}'));
  assert(isQuotaExhaustedError(403, '{"error":{"code":"exceeded_current_quota_error","message":"quota exhausted"}}'));
  assert(isQuotaExhaustedError(403, '{"error":{"message":"You\'ve reached the kimi usage limit"}}'));
  assert(isQuotaExhaustedError(403, '{"code":"exceeded_current_quota_error"}'));
});

Deno.test("invoke 提前刷新临期令牌并在 401 后重试一次", async () => {
  const okLines = [
    'data: {"type":"response.output_text.delta","output_index":0,"delta":"ok"}',
    'data: {"type":"response.output_text.done","output_index":0,"text":"ok"}',
    'data: {"type":"response.completed","response":{"usage":{"input_tokens":1,"output_tokens":1}}}',
  ];
  const okStream = () => streamResponse(okLines);

  const expired = jwt({
    sub: "user-1",
    exp: Math.floor(Date.now() / 1000) - 60,
  });
  const expiringDraft = await credentialDraft({
    accessToken: expired,
    refreshToken: "refresh-old",
    displayName: null,
  });
  let proactiveStreamCalls = 0;
  const proactive = await kimiProvider.invoke(
    {
      model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
      resource: kimiSnapshot(expiringDraft.privateData, "kimi-expiring"),
      request: request(),
    },
    { emit: () => {} },
    context({
      fetch: (url) => {
        assertEquals(url, "https://auth.kimi.com/api/oauth/token");
        return response({
          access_token: "token-new",
          refresh_token: "refresh-new",
        });
      },
      stream: (_url, init) => {
        proactiveStreamCalls++;
        assertEquals(init?.headers?.authorization, "Bearer token-new");
        return okStream();
      },
    }),
  );
  assertEquals(proactiveStreamCalls, 1);
  assert(
    proactive.status === "completed",
    `expected completed, received ${proactive.status}`,
  );
  const proactiveData = proactive.patch?.privateData as Record<string, unknown>;
  assertEquals(proactiveData.accessToken, "token-new");
  assertEquals(proactiveData.refreshToken, "refresh-new");

  // 401 后刷新一次再重试:首次用旧令牌,重试与补丁都用新令牌。
  const token = jwt({ sub: "user-1" });
  const retryDraft = await credentialDraft({
    accessToken: token,
    refreshToken: "refresh-old",
    displayName: null,
  });
  let retryStreamCalls = 0;
  const retried = await kimiProvider.invoke(
    {
      model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
      resource: kimiSnapshot(retryDraft.privateData, "kimi-retry"),
      request: request(),
    },
    { emit: () => {} },
    context({
      fetch: () => response({ access_token: "token-new", refresh_token: "refresh-new" }),
      stream: (_url, init) => {
        retryStreamCalls++;
        if (retryStreamCalls === 1) {
          assertEquals(init?.headers?.authorization, `Bearer ${token}`);
          return streamResponse(['{"error":"expired"}'], 401);
        }
        assertEquals(init?.headers?.authorization, "Bearer token-new");
        return okStream();
      },
    }),
  );
  assertEquals(retryStreamCalls, 2);
  assert(
    retried.status === "completed",
    `expected completed, received ${retried.status}`,
  );
  const retriedData = retried.patch?.privateData as Record<string, unknown>;
  assertEquals(retriedData.accessToken, "token-new");

  // 刷新授予被拒:账号判定为失效。
  const rejectedDraft = await credentialDraft({
    accessToken: jwt({ sub: "user-1" }),
    refreshToken: "refresh-old",
    displayName: null,
  });
  const rejected = await kimiProvider.invoke(
    {
      model: { id: "kimi-for-coding", displayName: "Kimi for Coding" },
      resource: kimiSnapshot(rejectedDraft.privateData, "kimi-rejected"),
      request: request(),
    },
    { emit: () => {} },
    context({
      fetch: () => response("{}", 401),
      stream: () => streamResponse(['{"error":"expired"}'], 401),
    }),
  );
  assert(
    rejected.status === "resource-error",
    `expected resource-error, received ${rejected.status}`,
  );
  assertEquals(rejected.patch.state, {
    status: "invalid",
    message: "Kimi authorization expired; sign in again",
  });
});

Deno.test("设备授权处理 pending 并在完成后产出资源草稿", async () => {
  const accessToken = jwt({ sub: "user-oauth", email: "oauth@kimi.com" });
  let requestNumber = 0;
  const flowContext = context({
    fetch: (url, init) => {
      requestNumber += 1;
      if (requestNumber === 1) {
        assertEquals(
          url,
          "https://auth.kimi.com/api/oauth/device_authorization",
        );
        assert(
          init?.body?.includes("client_id="),
          "device code request must carry the client id",
        );
        return response({
          device_code: "private-device-code",
          user_code: "ABCD-EFGH",
          verification_uri: "https://www.kimi.com/device",
          verification_uri_complete: "https://www.kimi.com/device?code=ABCD-EFGH",
          expires_in: 900,
          interval: 5,
        });
      }
      assertEquals(url, "https://auth.kimi.com/api/oauth/token");
      assert(init?.body?.includes("device_code=private-device-code"));
      if (requestNumber === 2) {
        return response({ error: "authorization_pending" }, 400);
      }
      return response({
        access_token: accessToken,
        refresh_token: "refresh-secret",
      });
    },
  });

  const begun = await kimiDeviceOAuth.begin(flowContext);
  assertEquals(begun.userCode, "ABCD-EFGH");
  assertEquals(
    begun.verificationUrlComplete,
    "https://www.kimi.com/device?code=ABCD-EFGH",
  );
  assertEquals(begun.pollIntervalMs, 5000);

  const pending = await kimiDeviceOAuth.poll(begun.session, flowContext);
  assertEquals(pending.status, "pending");

  const polled = await kimiDeviceOAuth.poll(begun.session, flowContext);
  assert(
    polled.status === "completed",
    `expected completed, received ${polled.status}`,
  );
  assertEquals(polled.resources[0].key, "kimi:user-oauth");
  assertEquals(requestNumber, 3);
});
