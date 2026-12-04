import type { JsonValue } from "cursor-byok:plugin";
import type { ModelEvent } from "cursor-byok:provider";
import { assert, assertEquals, context, jwt, request, snapshot, sse } from "./helpers.ts";
import { codexDeviceOAuth } from "../build-in/codex-auth/oauth.ts";
import { parseOfficialModels } from "../build-in/codex-auth/models.ts";
import { codexProvider, isQuotaError } from "../build-in/codex-auth/provider.ts";
import {
  accountData,
  accountHeaders,
  accountIdentity,
  consumeResetCardAction,
  credentialDraft,
  credentialImport,
  listResetCardsAction,
  parseCodexUsage,
  planTier,
  presentAccount,
  quotaState,
  RESOURCE_TYPE,
} from "../build-in/codex-auth/resources.ts";

const codexSnapshot = (privateData: JsonValue, id = "codex-resource") =>
  snapshot(RESOURCE_TYPE, "codex:acct-1", privateData, id);

Deno.test("账号身份、凭证导入与现算请求头", async () => {
  const token = jwt({
    "https://api.openai.com/auth": { chatgpt_account_id: "acct-1" },
    sub: "subject-1",
    email: "person@example.com",
  });
  assertEquals(await accountIdentity(token), {
    key: "codex:acct-1",
    displayName: "person@example.com",
  });
  const draft = await credentialDraft({
    accessToken: token,
    refreshToken: null,
    displayName: null,
  });
  assertEquals(draft.key, "codex:acct-1");
  const view = presentAccount(codexSnapshot(draft.privateData));
  assert(
    !JSON.stringify(view).includes(token),
    "resource view exposed an access token",
  );
  assertEquals(view.displayName, "person@example.com");

  const imported = await credentialImport.parse([
    {
      name: "auth.json",
      content: JSON.stringify({
        tokens: {
          access_token: "access-secret",
          refresh_token: "refresh-secret",
          id_token: jwt({ email: "person@example.com" }),
        },
      }),
    },
    { name: "broken.json", content: "{not json" },
  ], context({}));
  assertEquals(imported.warnings, ["broken.json: not valid JSON"]);
  assertEquals(imported.resources.length, 1);
  // 条目没有名字段时,展示名从 id_token 的 email 声明现算。
  const importedData = accountData(
    codexSnapshot(imported.resources[0].privateData),
  );
  assertEquals(importedData.displayName, "person@example.com");

  const headers = accountHeaders({
    accessToken: "token",
    refreshToken: null,
    accountId: "acct-1",
    displayName: "Account",
    quota: null,
  }, "text/event-stream");
  assertEquals(headers["User-Agent"], "codex_cli_rs/0.172.0 (external, cli)");
  assertEquals(headers["originator"], "codex_cli_rs");
  assertEquals(headers["ChatGPT-Account-Id"], "acct-1");
  assertEquals(headers["accept"], "text/event-stream");
});

Deno.test("用量按窗口长度归类,额度耗尽进入冷却,档位只改名非简单大写枚举", () => {
  const quota = parseCodexUsage({
    plan_type: "plus",
    rate_limit: {
      primary_window: { used_percent: 80, reset_at: 1_800_000_000 },
      secondary_window: { used_percent: 25, reset_at: 1_900_000_000 },
    },
    rate_limit_reset_credits: { available_count: 2 },
  }, 1_700_000_000_000);
  assertEquals(quota.planType, "plus");
  assertEquals(quota.weekly?.remainingPercent, 75);
  assertEquals(quota.fiveHour?.remainingPercent, 20);
  assertEquals(quota.weekly?.resetAtMs, 1_900_000_000_000);
  assertEquals(quota.resetCreditsAvailable, 2);
  assertEquals(quotaState(quota, 1_700_000_000_000), { status: "ready" });

  // 工作区订阅:primary 是 5 小时窗口,secondary 反而是月度窗口。
  const byWindow = parseCodexUsage({
    rate_limit: {
      primary_window: {
        used_percent: 40,
        reset_at: 1_800_000_000,
        limit_window_seconds: 18_000,
      },
      secondary_window: {
        used_percent: 10,
        reset_at: 2_000_000_000,
        limit_window_seconds: 2_592_000,
      },
    },
  }, 1_700_000_000_000);
  assertEquals(byWindow.fiveHour?.remainingPercent, 60);
  assertEquals(byWindow.weekly, null);
  assertEquals(byWindow.monthly?.remainingPercent, 90);

  const exhausted = parseCodexUsage({
    rate_limit: {
      primary_window: { used_percent: 100, reset_at: 1_800_000_000 },
      secondary_window: { used_percent: 100, reset_at: 1_900_000_000 },
    },
  }, 1_700_000_000_000);
  assertEquals(quotaState(exhausted, 1_700_000_000_000), {
    status: "cooling",
    retryAtMs: 1_900_000_000_000,
    message: "ChatGPT quota is exhausted",
  });

  assertEquals(planTier("team"), "BUSINESS");
  assertEquals(planTier("promax"), "PRO MAX");
  assertEquals(planTier("prolite"), "PRO");
  assertEquals(planTier("plus"), "PLUS");
  assertEquals(planTier(null), null);
});

Deno.test("重置卡列出安全元数据,消费后刷新额度", async () => {
  const resource = codexSnapshot({
    accessToken: "access-secret",
    accountId: "acct-1",
    refreshToken: null,
    displayName: "person@example.com",
    quota: null,
  });
  const listed = await listResetCardsAction.run(
    resource,
    null,
    context({
      fetch: (url, init) => {
        assertEquals(
          url,
          "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits",
        );
        assertEquals(init?.headers?.["ChatGPT-Account-Id"], "acct-1");
        return {
          status: 200,
          headers: {},
          body: JSON.stringify({
            available_count: 1,
            credits: [{
              id: "credit-1",
              reset_type: "codex_rate_limits",
              status: "available",
              granted_at: "2026-06-12T01:33:14Z",
              expires_at: "2026-07-12T01:33:14Z",
              title: "One free rate limit reset",
            }],
          }),
        };
      },
    }),
  );
  assertEquals(listed.cards, [{
    id: "credit-1",
    title: "One free rate limit reset",
    status: "available",
    grantedAtMs: Date.parse("2026-06-12T01:33:14Z"),
    expiresAtMs: Date.parse("2026-07-12T01:33:14Z"),
    fields: [{
      id: "reset-type",
      label: { "en-US": "Reset type", "zh-CN": "重置类型" },
      value: "codex_rate_limits",
    }],
  }]);

  let requestNumber = 0;
  const consumed = await consumeResetCardAction.run(
    resource,
    { cardId: "credit-1" },
    context({
      fetch: (url) => {
        requestNumber += 1;
        if (requestNumber === 1 || requestNumber === 4) {
          assertEquals(
            url,
            "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits",
          );
          return {
            status: 200,
            headers: {},
            body: JSON.stringify(
              requestNumber === 1
                ? {
                  available_count: 1,
                  credits: [{ id: "credit-1", status: "available" }],
                }
                : { available_count: 0, credits: [] },
            ),
          };
        }
        if (requestNumber === 2) {
          assertEquals(
            url,
            "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume",
          );
          return {
            status: 200,
            headers: {},
            body: JSON.stringify({ code: "reset" }),
          };
        }
        assertEquals(url, "https://chatgpt.com/backend-api/wham/usage");
        return {
          status: 200,
          headers: {},
          body: JSON.stringify({
            rate_limit_reset_credits: { available_count: 0 },
          }),
        };
      },
    }),
  );
  assertEquals(requestNumber, 4);
  assertEquals(consumed.cards, []);
  const quota = (consumed.patch?.privateData as Record<string, unknown>)
    .quota as Record<string, unknown>;
  assertEquals(quota.resetCreditsAvailable, 0);
  assertEquals(quota.weekly, null);
  assertEquals(quota.fiveHour, null);
});

Deno.test("模型发现排除隐藏模型并把默认模型排在最前", () => {
  const models = parseOfficialModels({
    default_model: "gpt-second",
    models: [
      {
        slug: "gpt-first",
        display_name: "GPT First",
        supported_in_api: true,
        visibility: "list",
        supported_reasoning_levels: [
          { effort: "low", description: "Fast responses" },
          { effort: "medium", description: "Balanced" },
        ],
      },
      { slug: "gpt-second", supported_in_api: true, visibility: "list" },
      { slug: "gpt-hidden", supported_in_api: true, visibility: "hidden" },
      { slug: "gpt-internal", supported_in_api: false, visibility: "list" },
    ],
  });
  assertEquals(models.map((model) => model.id), ["gpt-second", "gpt-first"]);
  assertEquals(models[1].capabilities, { images: true });
  assertEquals(models[1].privateData, { reasoningEfforts: ["low", "medium"] });
});

Deno.test("设备授权由宿主持有 session,轮询完成后产出资源草稿", async () => {
  const accessToken = jwt({
    "https://api.openai.com/auth": { chatgpt_account_id: "acct-oauth" },
    email: "oauth@example.com",
  });
  let requestNumber = 0;
  const flowContext = context({
    fetch: (url, init) => {
      requestNumber += 1;
      if (requestNumber === 1) {
        assertEquals(
          url,
          "https://auth.openai.com/api/accounts/deviceauth/usercode",
        );
        return {
          status: 200,
          headers: {},
          body: JSON.stringify({
            device_auth_id: "private-device-id",
            user_code: "ABCD-EFGH",
            expires_in: 900,
            interval: 5,
          }),
        };
      }
      if (requestNumber === 2) {
        assertEquals(
          url,
          "https://auth.openai.com/api/accounts/deviceauth/token",
        );
        return {
          status: 200,
          headers: {},
          body: JSON.stringify({
            authorization_code: "authorization-code",
            code_verifier: "pkce-verifier",
          }),
        };
      }
      assertEquals(url, "https://auth.openai.com/oauth/token");
      assert(init?.body?.includes("grant_type=authorization_code"));
      assert(init?.body?.includes("code_verifier=pkce-verifier"));
      return {
        status: 200,
        headers: {},
        body: JSON.stringify({
          access_token: accessToken,
          refresh_token: "refresh-secret",
        }),
      };
    },
  });

  const begun = await codexDeviceOAuth.begin(flowContext);
  assertEquals(begun.userCode, "ABCD-EFGH");
  assertEquals(begun.pollIntervalMs, 5000);

  const polled = await codexDeviceOAuth.poll(begun.session, flowContext);
  assert(
    polled.status === "completed",
    `expected completed, received ${polled.status}`,
  );
  assertEquals(polled.resources[0].key, "codex:acct-oauth");
  assertEquals(requestNumber, 3);
});

Deno.test("invoke 流式输出文本、用量与结束", async () => {
  const token = jwt({
    "https://api.openai.com/auth": { chatgpt_account_id: "acct-1" },
  });
  const draft = await credentialDraft({
    accessToken: token,
    refreshToken: null,
    displayName: null,
  });
  let requestBody = "";
  let requestHeaders: Record<string, string> = {};
  const events: ModelEvent[] = [];
  const result = await codexProvider.invoke(
    {
      model: {
        id: "gpt-test",
        displayName: "GPT Test",
        privateData: { reasoningEfforts: ["medium"] },
      },
      resource: codexSnapshot(draft.privateData, "codex-text"),
      request: request(128_000),
    },
    { emit: (event) => events.push(event) },
    context({
      stream: (url, init) => {
        assertEquals(url, "https://chatgpt.com/backend-api/codex/responses");
        requestBody = init?.body ?? "";
        requestHeaders = init?.headers ?? {};
        return {
          status: 200,
          headers: {},
          lines: sse([
            'data: {"type":"response.output_text.delta","delta":"Hel"}',
            'data: {"type":"response.output_text.delta","delta":"lo"}',
            'data: {"type":"response.completed","response":{"usage":{"input_tokens":10,"output_tokens":2,"input_tokens_details":{"cached_tokens":4}}}}',
          ]),
        };
      },
    }),
  );
  assertEquals(result, { status: "completed" });
  const body = JSON.parse(requestBody) as Record<string, unknown>;
  assertEquals(body.model, "gpt-test");
  assertEquals(body.store, false);
  assertEquals(body.reasoning, { summary: "auto", effort: "medium" });
  assertEquals(body.instructions, "You are a coding assistant.");
  assertEquals(body.include, ["reasoning.encrypted_content"]);
  assert(
    !("max_output_tokens" in body),
    "Codex endpoint rejects max_output_tokens",
  );
  assertEquals(body.service_tier, "priority");
  assertEquals(body.prompt_cache_key, "conversation-1");
  // 缓存亲和头与 prompt_cache_key 同源。
  assertEquals(
    requestHeaders["User-Agent"],
    "codex_cli_rs/0.172.0 (external, cli)",
  );
  assertEquals(requestHeaders["originator"], "codex_cli_rs");
  assertEquals(requestHeaders["session-id"], "conversation-1");
  assertEquals(requestHeaders["thread-id"], "conversation-1");
  assertEquals(requestHeaders["x-client-request-id"], "conversation-1");
  assertEquals(events, [
    { type: "text-start" },
    { type: "text-delta", text: "Hel" },
    { type: "text-delta", text: "lo" },
    {
      type: "usage",
      usage: {
        inputTokens: 10,
        outputTokens: 2,
        totalTokens: null,
        cacheReadTokens: 4,
        cacheWriteTokens: null,
        reasoningTokens: null,
      },
    },
    { type: "text-end" },
    { type: "done", reason: "stop" },
  ]);
});

Deno.test("invoke 流式输出工具调用与回放状态", async () => {
  const token = jwt({
    "https://api.openai.com/auth": { chatgpt_account_id: "acct-1" },
  });
  const draft = await credentialDraft({
    accessToken: token,
    refreshToken: null,
    displayName: null,
  });
  const events: ModelEvent[] = [];
  const result = await codexProvider.invoke(
    {
      model: { id: "gpt-test", displayName: "GPT Test" },
      resource: codexSnapshot(draft.privateData, "codex-tools"),
      request: request(128_000),
    },
    { emit: (event) => events.push(event) },
    context({
      stream: () => ({
        status: 200,
        headers: {},
        lines: sse([
          'data: {"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call-1","name":"read_file"}}',
          'data: {"type":"response.function_call_arguments.delta","output_index":0,"delta":"{\\"path\\":"}',
          'data: {"type":"response.function_call_arguments.delta","output_index":0,"delta":"\\"a.ts\\"}"}',
          'data: {"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","call_id":"call-1","name":"read_file","arguments":"{\\"path\\":\\"a.ts\\"}"}}',
          'data: {"type":"response.output_item.done","output_index":1,"item":{"type":"reasoning","encrypted_content":"opaque"}}',
          'data: {"type":"response.completed","response":{}}',
        ]),
      }),
    }),
  );
  assertEquals(result, { status: "completed" });
  assertEquals(events, [
    { type: "tool-call-start", index: 0, callId: "call-1", name: "read_file" },
    { type: "tool-call-arguments-delta", index: 0, delta: '{"path":' },
    { type: "tool-call-arguments-delta", index: 0, delta: '"a.ts"}' },
    { type: "tool-call-end", index: 0 },
    {
      type: "replay-state",
      providerKind: "openai_responses",
      value: { items: [{ type: "reasoning", encrypted_content: "opaque" }] },
    },
    { type: "done", reason: "tool-use" },
  ]);
});

Deno.test("invoke 将额度失败映射为冷却资源错误", async () => {
  assert(!isQuotaError("429 rate_limit_reached"));
  assert(isQuotaError("429 usage_limit_reached: 5-hour limit"));
  const token = jwt({
    "https://api.openai.com/auth": { chatgpt_account_id: "acct-1" },
  });
  const draft = await credentialDraft({
    accessToken: token,
    refreshToken: null,
    displayName: null,
  });
  const result = await codexProvider.invoke(
    {
      model: { id: "gpt-test", displayName: "GPT Test" },
      resource: codexSnapshot(draft.privateData, "codex-quota"),
      request: request(128_000),
    },
    { emit: () => {} },
    context({
      stream: () => ({
        status: 429,
        headers: {},
        lines: sse([
          '{"detail":"usage_limit_reached","reset_after_seconds":600}',
        ]),
      }),
    }),
  );
  assert(
    result.status === "resource-error",
    `expected resource-error, received ${result.status}`,
  );
  assert(
    result.patch.state?.status === "cooling",
    "quota failure should cool the resource",
  );
  assert(
    result.patch.state.retryAtMs !== undefined &&
      result.patch.state.retryAtMs > Date.now(),
    "cooling should carry the parsed reset time",
  );
});
