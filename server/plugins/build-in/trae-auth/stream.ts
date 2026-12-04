/**
 * 通过 `llm_utils_chat` 流式执行一轮 Trae CN 对话,把其命名 SSE 事件
 * (`output`、`token_usage`、`done`、`error`)映射成宿主事件。
 *
 * 网关也会在 HTTP 200 的流内用 `error` 事件报拒绝(`{"code":4008,...}`),
 * 因此流内 code 与 HTTP 失败共用一套分类:401/403 → authentication,
 * 4008 → quota,4011/4017/HTTP 429 → rate-limit,其余 → request。
 */
import type { PluginContext } from "cursor-byok:plugin";
import { isSuccess } from "cursor-byok:plugin";
import { number, object, rawText, tryParseJson } from "cursor-byok:json";
import type { LlmRequest, ProviderOutput } from "cursor-byok:provider";
import type { ModelSnapshot } from "cursor-byok:model";
import { ModelStream, retryAfterHeader, toolIndex } from "cursor-byok:stream";
import { buildRequestBody } from "./request.ts";
import { type AccountData, accountHeaders, CHAT_BASE_URL } from "./resources.ts";

const CHAT_PATH = "/api/agent/v3/llm_utils_chat";
const MAX_ERROR_LENGTH = 500;

export type TraeChatErrorKind =
  | "authentication"
  | "quota"
  | "rate-limit"
  | "request";

export class TraeChatError extends Error {
  constructor(
    readonly kind: TraeChatErrorKind,
    message: string,
    readonly retryAfterMs: number | null = null,
  ) {
    super(message);
    this.name = "TraeChatError";
  }
}

const ERROR_HINTS: Record<number, string> = {
  1005: "Trae requires a paid plan for this model",
  4001: "Trae does not serve this model under the request's function",
  4008: "Trae account quota is exhausted",
  4011: "Trae rate limit exceeded for this account",
  4017: "Trae temporarily restricted this account",
};

/** 4xxx 以下的失败码;未命名事件也按失败处理。 */
const KNOWN_FAILURE_CODES: ReadonlySet<number> = new Set([1005, 2001, 3004]);

function kindFor(
  code: number | null,
  status: number | null,
): TraeChatErrorKind {
  if (status === 401 || status === 403 || code === 401 || code === 403) {
    return "authentication";
  }
  if (code === 4008) return "quota";
  if (status === 429 || code === 4011 || code === 4017 || code === 3004) {
    return "rate-limit";
  }
  return "request";
}

function traeError(
  code: number | null,
  upstream: string,
  retryAfterMs: number | null,
  status: number | null,
): TraeChatError {
  const hint = code !== null
    ? ERROR_HINTS[code] ?? `Trae error ${code}`
    : status !== null
    ? `Trae HTTP ${status}`
    : "Trae request failed";
  const detail = upstream.trim();
  const message = (detail === "" ? hint : `${hint} · ${detail}`).slice(
    0,
    MAX_ERROR_LENGTH,
  );
  return new TraeChatError(kindFor(code, status), message, retryAfterMs);
}

function traeCode(value: unknown): number | null {
  const code = number(value);
  return code !== null && Number.isInteger(code) ? code : null;
}

function retryAfterMsOf(source: Record<string, unknown>): number | null {
  const ms = number(source["retry_after_ms"] ?? source["retryAfterMs"]);
  if (ms !== null && ms >= 0) return ms;
  const seconds = number(source["retry_after"] ?? source["retryAfter"]);
  return seconds !== null && seconds >= 0 ? seconds * 1000 : null;
}

/** 分类流内 `error` 事件或带失败码的未命名事件。 */
function failureFrom(record: Record<string, unknown>): TraeChatError {
  return traeError(
    traeCode(record["code"]),
    rawText(record["message"]) ?? "",
    retryAfterMsOf(record),
    null,
  );
}

async function httpError(
  status: number,
  headers: Record<string, string>,
  lines: AsyncIterable<string>,
): Promise<TraeChatError> {
  const chunks: string[] = [];
  for await (const line of lines) chunks.push(line);
  const body = chunks.join("\n");
  const record = object(tryParseJson(body));
  return traeError(
    record ? traeCode(record["code"]) : null,
    (record ? rawText(record["message"]) : null) ?? body,
    retryAfterHeader(headers),
    status,
  );
}

type SseEvent = { event?: string; data: string };

/** CRLF 容错、跳过注释、多行 data,并在末尾补发缺少空分隔符的事件。 */
async function* sseEvents(
  lines: AsyncIterable<string>,
): AsyncGenerator<SseEvent> {
  let event: string | undefined;
  let data: string[] = [];
  const dispatch = (): SseEvent | undefined => {
    if (data.length === 0) {
      event = undefined;
      return undefined;
    }
    const result: SseEvent = {
      ...(event ? { event } : {}),
      data: data.join("\n"),
    };
    event = undefined;
    data = [];
    return result;
  };
  for await (const rawLine of lines) {
    const line = rawLine.replace(/\r$/, "");
    if (line === "") {
      const emitted = dispatch();
      if (emitted) yield emitted;
      continue;
    }
    if (line.startsWith(":")) continue;
    const colon = line.indexOf(":");
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? "" : line.slice(colon + 1);
    if (value.startsWith(" ")) value = value.slice(1);
    if (field === "event") event = value;
    else if (field === "data") data.push(value);
  }
  const final = dispatch();
  if (final) yield final;
}

type Decoded =
  | {
    type: "output";
    text: string;
    reasoning: string | null;
    toolCalls: unknown[];
  }
  | { type: "usage"; value: unknown }
  | { type: "done"; reason: string | null }
  | { type: "failure"; error: TraeChatError }
  | { type: "skip" };

function decodeEvent(event: SseEvent): Decoded {
  if (event.data.trim() === "[DONE]") return { type: "done", reason: null };
  const record = object(tryParseJson(event.data));
  if (!record) return { type: "skip" };
  if (event.event === "error") {
    return { type: "failure", error: failureFrom(record) };
  }
  const code = traeCode(record["code"]);
  if (
    event.event === undefined && code !== null &&
    (code >= 4000 || KNOWN_FAILURE_CODES.has(code))
  ) {
    return { type: "failure", error: failureFrom(record) };
  }
  if (event.event === "token_usage") return { type: "usage", value: record };
  if (
    event.event === "done" ||
    (typeof record["finish_reason"] === "string" &&
      record["response"] === undefined)
  ) {
    return { type: "done", reason: rawText(record["finish_reason"]) };
  }
  if (
    event.event === "output" || record["response"] !== undefined ||
    record["reasoning_content"] !== undefined
  ) {
    return {
      type: "output",
      text: rawText(record["response"]) ?? "",
      reasoning: rawText(record["reasoning_content"]),
      toolCalls: Array.isArray(record["tool_calls"]) ? record["tool_calls"] : [],
    };
  }
  return { type: "skip" };
}

function updateTools(values: unknown[], stream: ModelStream): void {
  for (const [position, raw] of values.entries()) {
    const value = object(raw);
    if (!value) continue;
    const index = toolIndex(value["index"], position);
    const fn = object(value["function"]) ?? object(value["function_call"]) ??
      value;
    const rawArguments = fn["arguments"];
    const fragment = rawText(rawArguments) ??
      (rawArguments === undefined ? null : JSON.stringify(rawArguments));
    stream.tool(
      index,
      rawText(value["id"] ?? value["call_id"]),
      rawText(fn["name"]),
      fragment === null ? null : { text: fragment, snapshot: false },
    );
  }
}

/** 执行一轮对话并发出归一化事件;失败抛 `TraeChatError`。 */
export async function streamTraeChat(
  input: { model: ModelSnapshot; request: LlmRequest; account: AccountData },
  output: ProviderOutput,
  context: PluginContext,
): Promise<void> {
  const response = await context.network.stream(
    `${CHAT_BASE_URL}${CHAT_PATH}`,
    {
      purpose: "model",
      method: "POST",
      headers: accountHeaders(input.account, "text/event-stream"),
      body: buildRequestBody(input.model, input.request),
    },
  );
  if (!isSuccess(response.status)) {
    throw await httpError(response.status, response.headers, response.lines);
  }

  const stream = new ModelStream(output);
  let sawDone = false;
  for await (const event of sseEvents(response.lines)) {
    const decoded = decodeEvent(event);
    if (decoded.type === "failure") throw decoded.error;
    if (decoded.type === "done") {
      stream.setFinish(decoded.reason);
      sawDone = true;
      break;
    }
    if (decoded.type === "usage") stream.setUsage(decoded.value);
    if (decoded.type === "output") {
      if (decoded.reasoning !== null) {
        stream.reasoning({ text: decoded.reasoning, snapshot: false });
      }
      stream.text({ text: decoded.text, snapshot: false });
      updateTools(decoded.toolCalls, stream);
    }
  }
  stream.end("Trae", sawDone);
}
