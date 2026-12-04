import { assertEquals, context, request, streamResponse } from "../../../../../plugins/tests/helpers.ts";
import type { LlmRequest, ModelEvent } from "cursor-byok:provider";
import { buildResponsesBody, streamOpenAiResponses } from "cursor-byok:protocol/openai-responses";

type Run = { events: ModelEvent[] };

async function run(
  call: { request: LlmRequest; assistantPhase?: boolean },
  sse: unknown[],
): Promise<Run> {
  const events: ModelEvent[] = [];
  await streamOpenAiResponses(
    {
      url: "https://test.invalid",
      model: "test",
      request: call.request,
      assistantPhase: call.assistantPhase,
    },
    { emit: (event) => events.push(event) },
    context({
      stream: () => streamResponse(sse.map((event) => `data: ${JSON.stringify(event)}`)),
    }),
  );
  return { events };
}

function replayState(events: ModelEvent[]): ModelEvent {
  const replay = events.find((event) => event.type === "replay-state");
  if (!replay) throw new Error("expected a replay-state event");
  return replay;
}

function nextRequest(replay: ModelEvent, text = "answer"): LlmRequest {
  const value = request();
  value.messages = [
    {
      role: "assistant",
      text,
      thinking: "",
      replayState: replay.type === "replay-state" ? { providerKind: replay.providerKind, value: replay.value } : null,
      toolCalls: [],
    },
    { role: "user", content: [{ type: "text", text: "next" }] },
  ];
  return value;
}

const messageItem = (index: number, text: string, phase?: unknown) => ({
  type: "response.output_item.done",
  output_index: index,
  item: {
    type: "message",
    role: "assistant",
    content: [{ type: "output_text", text }],
    ...(phase === undefined ? {} : { phase }),
  },
});

Deno.test("Responses message phase reaches replay state and the next request body", async () => {
  const live = await run({ request: request(), assistantPhase: true }, [
    { type: "response.output_text.delta", output_index: 0, delta: "answer" },
    messageItem(0, "answer", "commentary"),
    { type: "response.completed", response: {} },
  ]);
  const replay = replayState(live.events);
  if (replay.type !== "replay-state") throw new Error("replay");
  assertEquals(replay.value, {
    items: [{
      type: "message",
      role: "assistant",
      content: "answer",
      phase: "commentary",
    }],
  });

  const body = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: nextRequest(replay),
    assistantPhase: true,
  });
  assertEquals(body.input, [
    {
      type: "message",
      role: "assistant",
      content: "answer",
      phase: "commentary",
    },
    { type: "message", role: "user", content: [{ type: "input_text", text: "next" }] },
  ]);
});

Deno.test("Responses absent phase is not invented on replay or on the next request", async () => {
  const live = await run({ request: request(), assistantPhase: true }, [
    { type: "response.output_text.delta", output_index: 0, delta: "answer" },
    messageItem(0, "answer"),
    { type: "response.completed", response: {} },
  ]);
  assertEquals(live.events.filter((event) => event.type === "replay-state"), []);

  const value = request();
  value.messages = [
    { role: "assistant", text: "answer", thinking: "", replayState: null, toolCalls: [] },
  ];
  const body = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: value,
    assistantPhase: true,
  });
  assertEquals(body.input, [{
    type: "message",
    role: "assistant",
    content: "answer",
  }]);
});

Deno.test("Responses explicit null phase is preserved in replay but never serialized upstream", async () => {
  const live = await run({ request: request(), assistantPhase: true }, [
    { type: "response.output_text.delta", output_index: 0, delta: "answer" },
    messageItem(0, "answer", null),
    { type: "response.completed", response: {} },
  ]);
  const replay = replayState(live.events);
  if (replay.type !== "replay-state") throw new Error("replay");
  assertEquals(replay.value, {
    items: [{
      type: "message",
      role: "assistant",
      content: "answer",
      phase: null,
    }],
  });

  const body = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: nextRequest(replay),
    assistantPhase: true,
  });
  assertEquals(body.input, [{
    type: "message",
    role: "assistant",
    content: "answer",
  }, { type: "message", role: "user", content: [{ type: "input_text", text: "next" }] }]);
});

Deno.test("Responses multiple assistant items keep order and never collapse into one phase", async () => {
  const live = await run({ request: request(), assistantPhase: true }, [
    { type: "response.output_text.delta", output_index: 0, delta: "work" },
    messageItem(0, "work", "commentary"),
    { type: "response.output_text.delta", output_index: 1, delta: "done" },
    messageItem(1, "done", "final_answer"),
    { type: "response.completed", response: {} },
  ]);
  const replay = replayState(live.events);
  if (replay.type !== "replay-state") throw new Error("replay");
  assertEquals(replay.value, {
    items: [
      {
        type: "message",
        role: "assistant",
        content: "work",
        phase: "commentary",
      },
      {
        type: "message",
        role: "assistant",
        content: "done",
        phase: "final_answer",
      },
    ],
  });

  const body = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: nextRequest(replay, "workdone"),
    assistantPhase: true,
  });
  assertEquals(body.input, [
    {
      type: "message",
      role: "assistant",
      content: "work",
      phase: "commentary",
    },
    {
      type: "message",
      role: "assistant",
      content: "done",
      phase: "final_answer",
    },
    { type: "message", role: "user", content: [{ type: "input_text", text: "next" }] },
  ]);
});

Deno.test("Responses mixed phase and phase-less assistant items keep every message", async () => {
  const live = await run({ request: request(), assistantPhase: true }, [
    { type: "response.output_text.delta", output_index: 0, delta: "work" },
    messageItem(0, "work", "commentary"),
    { type: "response.output_text.delta", output_index: 1, delta: "done" },
    messageItem(1, "done"),
    { type: "response.completed", response: {} },
  ]);
  const replay = replayState(live.events);
  if (replay.type !== "replay-state") throw new Error("replay");
  assertEquals(replay.value, {
    items: [
      {
        type: "message",
        role: "assistant",
        content: "work",
        phase: "commentary",
      },
      {
        type: "message",
        role: "assistant",
        content: "done",
      },
    ],
  });

  const body = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: nextRequest(replay, "workdone"),
    assistantPhase: true,
  });
  assertEquals(body.input, [
    {
      type: "message",
      role: "assistant",
      content: "work",
      phase: "commentary",
    },
    {
      type: "message",
      role: "assistant",
      content: "done",
    },
    { type: "message", role: "user", content: [{ type: "input_text", text: "next" }] },
  ]);
});

Deno.test("Responses phase is stripped for an endpoint without assistant phase support", async () => {
  const live = await run({ request: request(), assistantPhase: false }, [
    { type: "response.output_text.delta", output_index: 0, delta: "answer" },
    messageItem(0, "answer", "commentary"),
    { type: "response.completed", response: {} },
  ]);
  assertEquals(live.events.filter((event) => event.type === "replay-state"), []);

  const value = request();
  value.messages = [
    {
      role: "assistant",
      text: "answer",
      thinking: "",
      replayState: null,
      phase: "commentary",
      toolCalls: [],
    },
  ];
  const body = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: value,
    assistantPhase: false,
  });
  assertEquals(body.input, [{
    type: "message",
    role: "assistant",
    content: "answer",
  }]);
});

Deno.test("Responses replay keeps refusal text and never re-emits output annotations", async () => {
  const live = await run({ request: request(), assistantPhase: true }, [
    {
      type: "response.output_item.done",
      output_index: 0,
      item: {
        type: "message",
        role: "assistant",
        phase: "final_answer",
        content: [
          {
            type: "output_text",
            text: "answer",
            annotations: [{
              type: "url_citation",
              url: "https://example.invalid",
              title: "source",
              start_index: 0,
              end_index: 1,
            }],
          },
          { type: "refusal", refusal: " no" },
        ],
      },
    },
    { type: "response.completed", response: {} },
  ]);
  const replay = replayState(live.events);
  if (replay.type !== "replay-state") throw new Error("replay");
  assertEquals(replay.value, {
    items: [{
      type: "message",
      role: "assistant",
      content: "answer no",
      phase: "final_answer",
    }],
  });

  const body = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: nextRequest(replay),
    assistantPhase: true,
  });
  assertEquals(body.input, [
    {
      type: "message",
      role: "assistant",
      content: "answer no",
      phase: "final_answer",
    },
    { type: "message", role: "user", content: [{ type: "input_text", text: "next" }] },
  ]);
  if (JSON.stringify(body).includes("annotations")) {
    throw new Error("input annotations must not be re-emitted");
  }
});

Deno.test("Responses phase survives a tool call between assistant items", async () => {
  const live = await run({ request: request(), assistantPhase: true }, [
    { type: "response.output_text.delta", output_index: 0, delta: "work" },
    messageItem(0, "work", "commentary"),
    { type: "response.output_item.added", output_index: 1, item: { type: "function_call", call_id: "c1", name: "Read", arguments: "" } },
    { type: "response.function_call_arguments.delta", output_index: 1, delta: "{}" },
    { type: "response.output_item.done", output_index: 1, item: { type: "function_call", call_id: "c1", name: "Read", arguments: "{}" } },
    { type: "response.output_text.delta", output_index: 2, delta: "done" },
    messageItem(2, "done", "final_answer"),
    { type: "response.completed", response: {} },
  ]);
  const replay = replayState(live.events);
  if (replay.type !== "replay-state") throw new Error("replay");
  const items = (replay.value as { items: unknown[] }).items;
  assertEquals(items, [
    {
      type: "message",
      role: "assistant",
      content: "work",
      phase: "commentary",
    },
    { type: "function_call", call_id: "c1", name: "Read", arguments: "{}" },
    {
      type: "message",
      role: "assistant",
      content: "done",
      phase: "final_answer",
    },
  ]);

  const value = nextRequest(replay, "workdone");
  const assistant = value.messages[0];
  if (assistant.role !== "assistant") throw new Error("assistant");
  assistant.toolCalls = [{ index: 1, callId: "c1", name: "Read", arguments: {} }];
  const body = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: value,
    assistantPhase: true,
  });
  const expected = [
    {
      type: "message",
      role: "assistant",
      content: "work",
      phase: "commentary",
    },
    { type: "function_call", call_id: "c1", name: "Read", arguments: "{}" },
    {
      type: "message",
      role: "assistant",
      content: "done",
      phase: "final_answer",
    },
    { type: "message", role: "user", content: [{ type: "input_text", text: "next" }] },
  ];
  assertEquals(body.input, expected);

  // The next turn must reuse the exact same provider-visible prefix.
  value.messages.push({ role: "user", content: [{ type: "text", text: "again" }] });
  const followUp = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: value,
    assistantPhase: true,
  });
  assertEquals((followUp.input as unknown[]).slice(0, expected.length), expected);
});

Deno.test("Responses phase-less interleaved items keep the existing text-then-tools contract", async () => {
  const live = await run({ request: request(), assistantPhase: true }, [
    { type: "response.output_text.delta", output_index: 0, delta: "work" },
    messageItem(0, "work"),
    { type: "response.output_item.added", output_index: 1, item: { type: "function_call", call_id: "c1", name: "Read", arguments: "" } },
    { type: "response.function_call_arguments.delta", output_index: 1, delta: "{}" },
    { type: "response.output_item.done", output_index: 1, item: { type: "function_call", call_id: "c1", name: "Read", arguments: "{}" } },
    { type: "response.output_text.delta", output_index: 2, delta: "done" },
    messageItem(2, "done"),
    { type: "response.completed", response: {} },
  ]);
  assertEquals(live.events.filter((event) => event.type === "replay-state"), []);

  const value = request();
  value.messages = [
    {
      role: "assistant",
      text: "workdone",
      thinking: "",
      replayState: null,
      toolCalls: [{ index: 1, callId: "c1", name: "Read", arguments: {} }],
    },
    { role: "user", content: [{ type: "text", text: "next" }] },
  ];
  const body = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: value,
    assistantPhase: true,
  });
  assertEquals(body.input, [
    {
      type: "message",
      role: "assistant",
      content: "workdone",
    },
    { type: "function_call", call_id: "c1", name: "Read", arguments: "{}" },
    { type: "message", role: "user", content: [{ type: "input_text", text: "next" }] },
  ]);
});

Deno.test("Responses phase prefix is stable across a follow-up turn", async () => {
  const first = request();
  first.messages = [
    { role: "user", content: [{ type: "text", text: "first" }] },
    {
      role: "assistant",
      text: "answer",
      thinking: "",
      replayState: {
        providerKind: "openai_responses",
        value: {
          items: [
            { type: "reasoning", encrypted_content: "enc" },
            {
              type: "message",
              role: "assistant",
              content: "answer",
              phase: "commentary",
            },
          ],
        },
      },
      toolCalls: [],
    },
  ];
  const firstBody = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: first,
    assistantPhase: true,
  });
  const second = structuredClone(first);
  second.messages.push({ role: "user", content: [{ type: "text", text: "second" }] });
  const secondBody = buildResponsesBody({
    url: "https://test.invalid",
    model: "test",
    request: second,
    assistantPhase: true,
  });
  const firstInput = firstBody.input as unknown[];
  const secondInput = secondBody.input as unknown[];
  assertEquals(secondInput.slice(0, firstInput.length), firstInput);
  assertEquals(secondInput.length, firstInput.length + 1);
});
