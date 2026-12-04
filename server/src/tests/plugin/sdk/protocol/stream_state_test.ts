import { assertEquals, context, request, streamResponse } from "../../../../../plugins/tests/helpers.ts";
import type { ModelEvent } from "cursor-byok:provider";
import { buildResponsesBody, streamOpenAiResponses } from "cursor-byok:protocol/openai-responses";
import { buildChatBody, streamOpenAiChat } from "cursor-byok:protocol/openai-chat";

async function responses(events: unknown[]): Promise<ModelEvent[]> {
  const emitted: ModelEvent[] = [];
  await streamOpenAiResponses(
    { url: "https://test.invalid", model: "test", request: request() },
    { emit: (event) => emitted.push(event) },
    context({ stream: () => streamResponse(events.map((event) => `data: ${JSON.stringify(event)}`)) }),
  );
  return emitted;
}

Deno.test("Responses interleaved output indexes reconcile only their own suffix", async () => {
  const result = await responses([
    { type: "response.output_text.delta", output_index: 0, delta: "A" },
    { type: "response.output_text.delta", output_index: 1, delta: "B" },
    { type: "response.output_text.done", output_index: 0, text: "AC" },
    { type: "response.output_text.done", output_index: 1, text: "BD" },
    { type: "response.output_item.done", output_index: 0, item: { type: "message", content: [{ type: "output_text", text: "AC" }] } },
    { type: "response.completed", response: {} },
    { type: "response.failed" },
  ]);
  assertEquals(result.filter((event) => event.type === "text-delta").map((event) => event.text), ["A", "B", "C", "D"]);
  assertEquals(result.filter((event) => event.type === "done"), [{ type: "done", reason: "stop" }]);
});

Deno.test("R1: interleaved indexes preserve one open text block", async () => {
  assertEquals(
    await responses([
      { type: "response.output_text.delta", output_index: 0, delta: "A" },
      { type: "response.output_text.delta", output_index: 1, delta: "B" },
      { type: "response.output_text.delta", output_index: 0, delta: "C" },
      { type: "response.completed", response: {} },
    ]),
    [
      { type: "text-start" },
      { type: "text-delta", text: "A" },
      { type: "text-delta", text: "B" },
      { type: "text-delta", text: "C" },
      { type: "text-end" },
      { type: "done", reason: "stop" },
    ],
  );
});

Deno.test("R1: unindexed text belongs to the first explicit index", async () => {
  assertEquals(
    await responses([
      { type: "response.output_text.delta", delta: "pre" },
      { type: "response.output_text.done", output_index: 1, text: "prefix" },
      { type: "response.completed", response: {} },
    ]),
    [{ type: "text-start" }, { type: "text-delta", text: "pre" }, { type: "text-delta", text: "fix" }, { type: "text-end" }, { type: "done", reason: "stop" }],
  );
});

Deno.test("R1: incomplete preserves reasoning replay before length terminal", async () => {
  const item = { type: "reasoning", id: "r", encrypted_content: "encrypted" };
  assertEquals(
    await responses([
      { type: "response.output_item.done", output_index: 0, item },
      { type: "response.incomplete", response: { incomplete_details: { reason: "max_output_tokens" } } },
    ]),
    [{ type: "replay-state", providerKind: "openai_responses", value: { items: [item] } }, { type: "done", reason: "length" }],
  );
});

Deno.test("R1: both SDK protocols explicitly identify the model request", async () => {
  for (const protocol of [streamOpenAiChat, streamOpenAiResponses]) {
    let purpose: unknown;
    try {
      await protocol(
        { url: "https://test.invalid", model: "test", request: request() },
        { emit: () => {} },
        context({
          stream: (_url, init) => {
            purpose = (init as { purpose?: string }).purpose;
            return streamResponse([]);
          },
        }),
      );
    } catch { /* empty stream is deliberately invalid */ }
    assertEquals(purpose, "model");
  }
});

Deno.test("Responses item done followed by EOF is not a model terminal", async () => {
  let error: unknown;
  try {
    await responses([{ type: "response.output_item.done", output_index: 0, item: { type: "message", content: [{ type: "output_text", text: "partial" }] } }]);
  } catch (caught) {
    error = caught;
  }
  if (!(error instanceof Error) || !error.message.includes("without response.completed")) throw new Error("EOF was accepted as success");
});

Deno.test("Chat empty stop remains an explicit failure", async () => {
  const emitted: ModelEvent[] = [];
  let error: unknown;
  try {
    await streamOpenAiChat(
      { url: "https://test.invalid", model: "test", request: request() },
      { emit: (event) => emitted.push(event) },
      context({ stream: () => streamResponse(['data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}', "data: [DONE]"]) }),
    );
  } catch (caught) {
    error = caught;
  }
  if (!(error instanceof Error)) throw new Error("empty stop was accepted as success");
  assertEquals(emitted.filter((event) => event.type === "done"), []);
});

// Keep text open before reasoning arrives: all three block kinds are live at
// the terminal boundary, rather than thinking having already ended on content.
const chatOpenBlocks = [
  'data: {"choices":[{"delta":{"content":"partial"}}]}',
  'data: {"choices":[{"delta":{"reasoning_content":"reason","tool_calls":[{"index":3,"id":"call-3","function":{"name":"Read","arguments":"{"}}]}}]}',
];

async function chatTerminal(lines: string[]): Promise<{ events: ModelEvent[]; error: unknown }> {
  const events: ModelEvent[] = [];
  let error: unknown;
  try {
    await streamOpenAiChat(
      { url: "https://test.invalid", model: "test", request: request() },
      { emit: (event) => events.push(event) },
      context({ stream: () => streamResponse([...chatOpenBlocks, ...lines]) }),
    );
  } catch (caught) {
    error = caught;
  }
  assertEquals(events.filter((event) => event.type.endsWith("-start")), [
    { type: "text-start" },
    { type: "thinking-start" },
    { type: "tool-call-start", index: 3, callId: "call-3", name: "Read" },
  ]);
  assertEquals(events.filter((event) => event.type.endsWith("-delta")).slice(0, 3), [
    { type: "text-delta", text: "partial" },
    { type: "thinking-delta", text: "reason" },
    { type: "tool-call-arguments-delta", index: 3, delta: "{" },
  ]);
  return { events, error };
}

function assertChatBlocksClosed(events: ModelEvent[]): void {
  assertEquals(events.filter((event) => event.type.endsWith("-end")), [
    { type: "thinking-end" },
    { type: "text-end" },
    { type: "tool-call-end", index: 3 },
  ]);
}

Deno.test("Chat normal terminal closes every started block exactly once", async () => {
  const { events, error } = await chatTerminal([
    'data: {"choices":[{"delta":{"tool_calls":[{"index":3,"function":{"arguments":"}"}}]},"finish_reason":"tool_calls"}]}',
    "data: [DONE]",
  ]);
  assertEquals(error, undefined);
  assertChatBlocksClosed(events);
  assertEquals(events.filter((event) => event.type === "done"), [{ type: "done", reason: "tool-use" }]);
  assertEquals(events.filter((event) => event.type === "usage"), []);
});

// The SDK documents explicit block boundaries but does not specify who unwinds
// an invocation that throws. Error cleanup is therefore asserted end-to-end in
// the host tests, allowing either the parser or its consumer to own that work.
Deno.test("Chat content_filter preserves partial blocks and usage without success", async () => {
  const { events, error } = await chatTerminal([
    'data: {"choices":[{"delta":{},"finish_reason":"content_filter"}],"usage":{"prompt_tokens":5,"completion_tokens":1,"total_tokens":6}}',
    "data: [DONE]",
  ]);
  if (!(error instanceof Error) || !error.message.includes("content filter")) throw new Error("expected terminal content filter error");
  assertEquals(events.filter((event) => event.type === "usage").map((event) => [event.usage.inputTokens, event.usage.outputTokens]), [[5, 1]]);
  assertEquals(events.filter((event) => event.type === "done" || event.type === "replay-state"), []);
});

Deno.test("Chat invalid JSON preserves partial blocks without terminal metadata", async () => {
  const { events, error } = await chatTerminal(["data: {invalid-json"]);
  if (!(error instanceof Error) || !error.message.includes("invalid JSON")) throw new Error("expected SSE JSON parse error");
  assertEquals(events.filter((event) => event.type === "done" || event.type === "usage" || event.type === "replay-state"), []);
});

Deno.test("Chat tool delta without index is a protocol error", async () => {
  const emitted: ModelEvent[] = [];
  let error: unknown;
  try {
    await streamOpenAiChat(
      { url: "https://test.invalid", model: "test", request: request() },
      { emit: (event) => emitted.push(event) },
      context({
        stream: () =>
          streamResponse([
            'data: {"choices":[{"index":0,"delta":{"tool_calls":[{"id":"call-1","function":{"name":"Read","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}',
            "data: [DONE]",
          ]),
      }),
    );
  } catch (caught) {
    error = caught;
  }
  if (!(error instanceof Error) || !error.message.includes("missing index")) {
    throw new Error("missing index was guessed from the array position");
  }
  assertEquals(emitted.filter((event) => event.type === "tool-call-start"), []);
  assertEquals(emitted.filter((event) => event.type === "done"), []);
});

Deno.test("Chat non-object tool delta is a protocol error instead of being skipped", async () => {
  for (const toolDelta of [null, "not-an-object"]) {
    const emitted: ModelEvent[] = [];
    let error: unknown;
    try {
      await streamOpenAiChat(
        { url: "https://test.invalid", model: "test", request: request() },
        { emit: (event) => emitted.push(event) },
        context({
          stream: () =>
            streamResponse([
              `data: ${
                JSON.stringify({
                  choices: [{
                    index: 0,
                    delta: { content: "partial", tool_calls: [toolDelta] },
                    finish_reason: "tool_calls",
                  }],
                })
              }`,
              "data: [DONE]",
            ]),
        }),
      );
    } catch (caught) {
      error = caught;
    }
    if (!(error instanceof Error) || !error.message.includes("missing index")) {
      throw new Error(`${JSON.stringify(toolDelta)} was skipped instead of failing closed`);
    }
    assertEquals(emitted.filter((event) => event.type === "tool-call-start"), []);
    assertEquals(emitted.filter((event) => event.type === "done"), []);
  }
});

Deno.test("Chat tool messages carry text only and images move to a following user message", () => {
  const value = request();
  value.messages = [
    {
      role: "assistant",
      text: "",
      thinking: "",
      replayState: null,
      toolCalls: [
        { index: 0, callId: "call-1", name: "Read", arguments: {} },
        { index: 1, callId: "call-2", name: "Read", arguments: {} },
      ],
    },
    {
      role: "tool",
      callId: "call-1",
      name: "Read",
      content: "",
      isError: false,
      parts: [{ type: "image", mediaType: "image/png", dataBase64: "AQID" }],
    },
    {
      role: "tool",
      callId: "call-2",
      name: "Read",
      content: "",
      isError: false,
      parts: [
        { type: "text", text: "done" },
        { type: "image", mediaType: "image/jpeg", dataBase64: "BAUG" },
      ],
    },
    { role: "user", content: [{ type: "text", text: "continue" }] },
  ];
  const messages = buildChatBody({ url: "https://test.invalid", model: "test", request: value })
    .messages as Array<Record<string, unknown>>;
  assertEquals(messages.map((message) => message.role), ["system", "assistant", "tool", "tool", "user", "user"]);
  assertEquals(messages.slice(2, 4).map((message) => message.content), ["", "done"]);
  assertEquals(messages[4].content, [
    { type: "image_url", image_url: { url: "data:image/png;base64,AQID" } },
    { type: "image_url", image_url: { url: "data:image/jpeg;base64,BAUG" } },
  ]);
  assertEquals(messages[5].content, "continue");
});

Deno.test("Responses body is stateless and replay omits null encrypted content", () => {
  const value = request();
  value.messages = [
    { role: "user", content: [{ type: "text", text: "hi" }] },
    {
      role: "assistant",
      text: "answer",
      thinking: "",
      replayState: {
        providerKind: "openai_responses",
        value: {
          items: [
            { type: "reasoning", id: "r", summary: [], content: [], encrypted_content: null },
          ],
        },
      },
      toolCalls: [],
    },
  ];
  const body = buildResponsesBody({ url: "https://test.invalid", model: "test", request: value });
  assertEquals(body.store, false);
  const input = body.input as Array<Record<string, unknown>>;
  assertEquals(input[1], { type: "reasoning", id: "r", summary: [], content: [] });
});

Deno.test("Responses usage reports cache write tokens", async () => {
  const events = await responses([{
    type: "response.completed",
    response: {
      usage: {
        input_tokens: 11,
        output_tokens: 2,
        total_tokens: 13,
        input_tokens_details: { cached_tokens: 3, cache_write_tokens: 5 },
        output_tokens_details: { reasoning_tokens: 1 },
      },
    },
  }]);
  assertEquals(events.filter((event) => event.type === "usage"), [{
    type: "usage",
    usage: {
      inputTokens: 11,
      outputTokens: 2,
      totalTokens: 13,
      cacheReadTokens: 3,
      cacheWriteTokens: 5,
      reasoningTokens: 1,
    },
  }]);
});

Deno.test("Chat usage reports cache write tokens", async () => {
  const emitted: ModelEvent[] = [];
  await streamOpenAiChat(
    { url: "https://test.invalid", model: "test", request: request() },
    { emit: (event) => emitted.push(event) },
    context({
      stream: () =>
        streamResponse([
          'data: {"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":11,"completion_tokens":2,"total_tokens":13,"prompt_tokens_details":{"cached_tokens":3,"cache_write_tokens":5},"completion_tokens_details":{"reasoning_tokens":1}}}',
          "data: [DONE]",
        ]),
    }),
  );
  assertEquals(emitted.filter((event) => event.type === "usage"), [{
    type: "usage",
    usage: {
      inputTokens: 11,
      outputTokens: 2,
      totalTokens: 13,
      cacheReadTokens: 3,
      cacheWriteTokens: 5,
      reasoningTokens: 1,
    },
  }]);
});

Deno.test("Responses incomplete retains usage and distinguishes output limit from filtering", async () => {
  const events = await responses([{ type: "response.incomplete", response: { incomplete_details: { reason: "max_output_tokens" }, usage: { input_tokens: 11, output_tokens: 7 } } }]);
  assertEquals(events.filter((event) => event.type === "usage").map((event) => [event.usage.inputTokens, event.usage.outputTokens]), [[11, 7]]);
  assertEquals(events.filter((event) => event.type === "done"), [{ type: "done", reason: "length" }]);
  let error: unknown;
  try {
    await responses([{ type: "response.incomplete", response: { incomplete_details: { reason: "content_filter" } } }]);
  } catch (caught) {
    error = caught;
  }
  if (!(error instanceof Error) || !error.message.includes("content_filter")) throw new Error("filtering was misclassified as length");
});
