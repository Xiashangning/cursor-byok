import type { JsonValue } from "cursor-byok:plugin";
import type { LlmRequest } from "cursor-byok:provider";
import { buildChatBody } from "cursor-byok:protocol/openai-chat";
import { buildResponsesBody } from "cursor-byok:protocol/openai-responses";
import { object } from "cursor-byok:json";
import { assertEquals, request } from "../../../../../plugins/tests/helpers.ts";
import { buildRequestBody } from "../../../../../plugins/build-in/qoder-auth/request.ts";

const patch = "*** Begin Patch\n*** Update File: /t\n@@\n-old\n+é\n*** End Patch";
const forms: JsonValue[] = [
  { patch },
  patch,
  JSON.stringify(patch),
  '"abc"',
  "null",
  "[1]",
  "42",
  '{"patch":',
  { patch: JSON.stringify({ patch }) },
  {},
];

function bodies(value: LlmRequest): Record<string, JsonValue>[] {
  const call = { url: "https://test.invalid", model: "test", request: value };
  return [
    buildChatBody(call),
    buildResponsesBody(call),
    buildRequestBody(
      { id: "test", displayName: "Test", privateData: null },
      value,
      { accessToken: "test", refreshToken: null, userId: null, userName: null, machineId: "test", accessExpiresAtMs: null, refreshExpiresAtMs: null, profile: null, quota: null, userType: null },
      { requestId: "test", requestSetId: "test", sessionId: "test" },
    ),
  ];
}

Deno.test("all three plugin serializers preserve source execution text and history prefixes", () => {
  // Each argument shape plus exact/case/suffix name boundaries, not their
  // Cartesian product. Every serializer retains replay and prefix assertions.
  const cases = [
    ...forms.map((argumentsValue) => ({ name: "ApplyPatch", argumentsValue })),
    ...["Read", "apply_patch", "ApplyPatch-v2"].map((name) => ({ name, argumentsValue: patch })),
  ];
  for (const { name, argumentsValue } of cases) {
    const value = request();
    value.messages = [{ role: "assistant", text: "", thinking: "", replayState: null, toolCalls: [{ index: 0, callId: "call", name, arguments: argumentsValue }] }];
    const expected = typeof argumentsValue === "string" ? argumentsValue : JSON.stringify(argumentsValue);
    const original = bodies(value);
    const restored = JSON.parse(JSON.stringify(value)) as LlmRequest;
    const replay = bodies(restored);
    restored.messages.push({ role: "user", content: [{ type: "text", text: "continue" }] });
    const next = bodies(restored);
    for (let index = 0; index < original.length; index++) {
      const field = index === 1 ? "input" : "messages";
      const before = original[index][field] as JsonValue[];
      assertEquals(replay[index][field], before);
      assertEquals((next[index][field] as JsonValue[]).slice(0, before.length), before);
      const assistant = before.map(object).find((message) => index === 1 ? message?.type === "function_call" : message?.role === "assistant");
      if (!assistant) throw new Error("missing tool call");
      const fn = index === 1 ? assistant : object(object((assistant.tool_calls as JsonValue[])[0])?.function);
      if (!fn) throw new Error("missing function");
      assertEquals(fn.arguments, expected);
      assertEquals(fn.name, name);
    }
  }
});
