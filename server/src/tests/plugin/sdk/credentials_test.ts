import { assertEquals, context } from "../../../../plugins/tests/helpers.ts";
import { accountImportSupport } from "../../../plugin/sdk/credentials.ts";

Deno.test("账号导入从原始凭证文件收集条目,坏文件只告警", async () => {
  const support = accountImportSupport({
    providerName: "Demo",
    envKey: "DEMO_API_KEY",
    draft: async (credential) => ({
      key: `demo:${credential.accessToken}`,
      privateData: { token: credential.accessToken },
    }),
  });

  const imported = await support.parse([
    { name: "env.json", content: JSON.stringify({ items: [{ DEMO_API_KEY: "token-1" }] }) },
    { name: "broken.json", content: "not json" },
  ], context({}));

  assertEquals(imported.resources, [{
    key: "demo:token-1",
    privateData: { token: "token-1" },
  }]);
  assertEquals(imported.warnings, ["broken.json: not valid JSON"]);
});

Deno.test("账号导入还原批量导出条目,坏条目与坏文件只告警", async () => {
  const support = accountImportSupport({
    providerName: "Demo",
    restore: async (account) => {
      if (account.token !== "ok") throw new Error("missing token");
      return { key: `demo:${account.token}`, privateData: { token: account.token } };
    },
  });

  const imported = await support.parse([
    {
      name: "export.json",
      content: JSON.stringify({ accounts: [{ token: "ok" }, { nope: true }, 42] }),
    },
    { name: "wrong.json", content: "{}" },
  ], context({}));

  assertEquals(imported.resources, [{
    key: "demo:ok",
    privateData: { token: "ok" },
  }]);
  assertEquals(imported.warnings, [
    "export.json: account 2 is invalid: missing token",
    "export.json: account 3 is not an object",
    "wrong.json: missing accounts array",
  ]);
});
