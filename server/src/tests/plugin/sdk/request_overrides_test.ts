import { assert, assertEquals } from "../../../../plugins/tests/helpers.ts";
import { applyPluginExtraParams, applyPluginRequestOverrides } from "../../../plugin/sdk/request_overrides.ts";

function assertThrows(run: () => unknown, message: string): void {
  let error: unknown;
  try {
    run();
  } catch (cause) {
    error = cause;
  }
  assert(error instanceof Error && error.message.includes(message), `expected error containing: ${message}`);
}

Deno.test("model requests merge custom headers and extra JSON params last", () => {
  const init = applyPluginRequestOverrides({
    purpose: "model",
    method: "POST",
    headers: { authorization: "Bearer plugin", "content-type": "application/json" },
    body: JSON.stringify({ model: "plugin-model", stream: true, temperature: 1 }),
  }, {
    headers: { authorization: "Bearer user", "x-tenant": "tenant-a" },
    extraParams: { temperature: 0.2, service_tier: "priority" },
  });
  assertEquals(init.headers, {
    authorization: "Bearer user",
    "content-type": "application/json",
    "x-tenant": "tenant-a",
  });
  assertEquals(JSON.parse(init.body ?? "null"), {
    model: "plugin-model",
    stream: true,
    temperature: 0.2,
    service_tier: "priority",
  });
});

Deno.test("nested extra params extend the generated request body", () => {
  const init = applyPluginRequestOverrides({
    purpose: "model",
    body: JSON.stringify({
      model: "plugin-model",
      reasoning: { summary: "auto", effort: "high" },
      metadata: { tags: ["generated"], keep: true },
    }),
  }, {
    extraParams: {
      reasoning: { summary: "detailed" },
      metadata: { tags: ["custom"] },
    },
  });
  assertEquals(JSON.parse(init.body ?? "null"), {
    model: "plugin-model",
    reasoning: { summary: "detailed", effort: "high" },
    metadata: { tags: ["custom"], keep: true },
  });

  const replaced = applyPluginRequestOverrides({
    purpose: "model",
    body: JSON.stringify({ model: "plugin-model", output_config: "generated" }),
  }, { extraParams: { output_config: { effort: "high" } } });
  assertEquals(JSON.parse(replaced.body ?? "null"), {
    model: "plugin-model",
    output_config: { effort: "high" },
  });

  const deep = applyPluginRequestOverrides({
    purpose: "model",
    body: JSON.stringify({ model: "plugin-model", metadata: { nested: { generated: true } } }),
  }, { extraParams: { metadata: { nested: { custom: 1 } } } });
  assertEquals(JSON.parse(deep.body ?? "null"), {
    model: "plugin-model",
    metadata: { nested: { generated: true, custom: 1 } },
  });

  const cleared = applyPluginRequestOverrides({
    purpose: "model",
    body: JSON.stringify({ model: "plugin-model", reasoning: { effort: "high" } }),
  }, { extraParams: { reasoning: null } });
  assertEquals(JSON.parse(cleared.body ?? "null"), {
    model: "plugin-model",
    reasoning: null,
  });
});

Deno.test("extra params keep JSON keys literal instead of invoking prototype setters", () => {
  const init = applyPluginRequestOverrides({
    purpose: "model",
    body: JSON.stringify({ model: "plugin-model", keep: true }),
  }, { extraParams: JSON.parse('{"__proto__": {"polluted": true}}') });
  const body = JSON.parse(init.body ?? "null");
  assertEquals(Object.getPrototypeOf(body), Object.prototype);
  assert(Object.prototype.hasOwnProperty.call(body, "__proto__"));
  assertEquals(body["__proto__"], { polluted: true });
  assertEquals(({} as Record<string, unknown>).polluted, undefined);
});

Deno.test("auxiliary requests and disabled overrides stay unchanged", () => {
  const init = {
    purpose: "auxiliary" as const,
    headers: { authorization: "Bearer plugin" },
    body: '{"token":"plugin"}',
  };
  assertEquals(
    applyPluginRequestOverrides(init, {
      headers: { authorization: "Bearer user" },
      extraParams: { token: "user" },
    }),
    init,
  );
  assertEquals(applyPluginRequestOverrides({ ...init, purpose: "model" }), { ...init, purpose: "model" });
});

Deno.test("extra params reject structural fields and non-object bodies", () => {
  assertThrows(() =>
    applyPluginRequestOverrides({ purpose: "model", body: "{}" }, {
      extraParams: { model: "other" },
    }), "cannot replace model");
  assertThrows(() =>
    applyPluginRequestOverrides({ purpose: "model", body: "{}" }, {
      extraParams: ["temperature"] as never,
    }), "model extra params must be an object");
  for (const body of ["not json", "null", "[]", '"text"']) {
    assertThrows(() =>
      applyPluginRequestOverrides({ purpose: "model", body }, {
        extraParams: { temperature: 0.2 },
      }), "JSON object request body");
  }
});

Deno.test("structured extra params preserve the full-body recursive merge contract", () => {
  const generated = {
    stream: true,
    temperature: 1,
    parameters: { max_tokens: 100, reasoning_effort: "medium" },
    chat_context: { extra: { generated: true } },
  };
  assertEquals(applyPluginExtraParams(generated, {}), generated);
  assertEquals(
    applyPluginExtraParams(generated, {
      temperature: 0.2,
      parameters: { reasoning_effort: "high" },
      chat_context: { extra: { custom: "merged" } },
    }),
    {
      stream: true,
      temperature: 0.2,
      parameters: { max_tokens: 100, reasoning_effort: "high" },
      chat_context: { extra: { generated: true, custom: "merged" } },
    },
  );
  assertThrows(() => applyPluginExtraParams(generated, { stream: false }), "cannot replace stream");
  assertThrows(
    () => applyPluginExtraParams(generated, { prompt_cache_key: "other" }),
    "cannot replace prompt_cache_key",
  );
  assertThrows(() => applyPluginExtraParams(generated, ["temperature"] as never), "must be an object");
});

Deno.test("host null disables extra params while null patch leaves remain supported", () => {
  const generated = { stream: true, reasoning: { effort: "high" } };
  assertEquals(applyPluginExtraParams(generated, null), generated);
  assertEquals(applyPluginExtraParams(generated, { reasoning: null }), {
    stream: true,
    reasoning: null,
  });
  for (const extraParamsApplied of [false, true]) {
    const init = applyPluginRequestOverrides({
      purpose: "model",
      headers: { authorization: "Bearer plugin" },
      body: JSON.stringify(generated),
      extraParamsApplied,
    }, {
      headers: { authorization: "Bearer user" },
      extraParams: null,
    });
    assertEquals(init.body, JSON.stringify(generated));
    assertEquals(init.headers, { authorization: "Bearer user" });
  }
});

Deno.test("provider-applied extra params skip JSON patching but keep headers and validation", () => {
  const init = applyPluginRequestOverrides({
    purpose: "model",
    headers: { authorization: "Bearer signed", "x-generated": "yes" },
    body: "opaque-encoded-body",
    extraParamsApplied: true,
  }, {
    headers: { "x-user": "override" },
    extraParams: { temperature: 0.2 },
  });
  assertEquals(init.body, "opaque-encoded-body");
  assertEquals(init.headers, {
    authorization: "Bearer signed",
    "x-generated": "yes",
    "x-user": "override",
  });
  assertThrows(() =>
    applyPluginRequestOverrides({
      purpose: "model",
      body: "opaque-encoded-body",
      extraParamsApplied: true,
    }, { extraParams: { model: "other" } }), "cannot replace model");
  assertThrows(() =>
    applyPluginRequestOverrides({
      purpose: "model",
      body: "opaque-encoded-body",
      extraParamsApplied: true,
    }, { extraParams: ["temperature"] as never }), "must be an object");
});
