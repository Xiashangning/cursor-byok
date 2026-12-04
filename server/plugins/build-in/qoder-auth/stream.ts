/**
 * 通过签名的 CLI 网关流式执行一轮 Qoder agent 对话,把 SSE 帧映射成宿主事件。
 *
 * 每帧形如 `{"body": "<json>", "statusCodeValue": 200, "statusCode": "OK"}`,
 * 包裹一个 OpenAI 形状的 chunk;失败也走同一通道(HTTP 200 + 非 200 的
 * statusCodeValue,或 body 内的 code 如 105 "Login expired"),因此两层都要
 * 先分类再信任流。
 */
import type { JsonValue, PluginContext } from "cursor-byok:plugin";
import { isSuccess } from "cursor-byok:plugin";
import { number, object, rawText, tryParseJson } from "cursor-byok:json";
import { applyPluginExtraParams, type LlmRequest, type ProviderOutput } from "cursor-byok:provider";
import type { ModelSnapshot } from "cursor-byok:model";
import { ModelStream, retryAfterHeader, type StreamText, toolIndex } from "cursor-byok:stream";
import { buildRequestBody, requestIdentity } from "./request.ts";
import type { AccountData } from "./resources.ts";
import { cosySession, qoderEncode } from "./sign.ts";

const HOSTS = [
  "https://api1.qoder.sh",
  "https://api2.qoder.sh",
  "https://api3.qoder.sh",
];
const CHAT_PATH = "/algo/api/v2/service/pro/sse/agent_chat_generation" +
  "?FetchKeys=llm_model_result&AgentId=agent_common&Encode=1";

export class QoderChatError extends Error {
  constructor(
    readonly status: number | null,
    message: string,
    readonly retryAfterMs: number | null = null,
    readonly refreshableAuth = false,
  ) {
    super(message);
    this.name = "QoderChatError";
  }
}

function errorMessage(value: unknown): string {
  if (typeof value === "string") {
    const parsed = tryParseJson(value);
    return parsed === null ? value : errorMessage(parsed);
  }
  const source = object(value);
  if (!source) return String(value ?? "Qoder request failed");
  const nested = object(source.error);
  return rawText(
    source.message ?? source.detail ?? nested?.message ??
      source.error_description ?? source.error,
  ) ?? JSON.stringify(source);
}

function retryDelayMs(value: unknown): number | null {
  const source = object(
    typeof value === "string" ? tryParseJson(value) : value,
  );
  if (!source) return null;
  const milliseconds = number(source.retryAfterMs ?? source.retry_after_ms);
  if (milliseconds !== null && milliseconds >= 0) return milliseconds;
  const seconds = number(
    source.retryAfter ?? source.retry_after ?? source.retryAfterSeconds,
  );
  if (seconds !== null && seconds >= 0) return seconds * 1000;
  const queue = object(source.queue);
  const wait = number(queue?.waitTime ?? queue?.wait_time ?? source.waitTime);
  if (wait !== null && wait >= 0) return wait;
  return retryDelayMs(source.error) ?? retryDelayMs(source.body);
}

function upstreamError(status: number | null, body: unknown): QoderChatError {
  return new QoderChatError(
    status,
    status === null
      ? `Qoder error: ${errorMessage(body)}`
      : `Qoder error ${status}: ${errorMessage(body)}`,
    retryDelayMs(body),
  );
}

/** body 内的失败,如 `{"code":"105","message":"Login expired"}`。 */
function chunkFailure(chunk: Record<string, unknown>): QoderChatError | null {
  const nested = object(chunk.error);
  const code = chunk.code ?? nested?.code ?? chunk.status ?? chunk.statusCode;
  const failed = (chunk.error !== undefined && chunk.error !== null) ||
    (code !== undefined && code !== null && code !== "" && code !== 200 &&
      code !== "OK");
  if (!failed) return null;
  return upstreamError(
    number(code) ?? number(chunk.status ?? nested?.status),
    chunk,
  );
}

function payloadFromBlock(lines: string[]): string | null {
  if (lines.length === 0) return null;
  // 网关可能把裸换行塞进 data:;合法 JSON 不含裸换行,拼回整块可还原字节。
  const joined = lines.join("");
  const data = joined.indexOf("data:");
  if (data < 0) return null;
  const payload = joined.slice(data + 5);
  return payload.startsWith(" ") ? payload.slice(1) : payload;
}

function completePayload(value: string): boolean {
  return value.trim() === "[DONE]" || tryParseJson(value) !== null;
}

/** 重组普通 SSE 事件与 Qoder 偶发的碎片帧。 */
async function* ssePayloads(
  lines: AsyncIterable<string>,
): AsyncGenerator<string> {
  let block: string[] = [];
  for await (const rawLine of lines) {
    const line = rawLine.replace(/\r$/, "");
    if (!line) {
      const payload = payloadFromBlock(block);
      if (payload) yield payload;
      block = [];
      continue;
    }
    if (block.length > 0 && line.startsWith("data:")) {
      const payload = payloadFromBlock(block);
      // 不完整帧继续收集;完整帧即使网关漏了空行也按独立事件交付。
      if (payload && completePayload(payload)) {
        yield payload;
        block = [];
      }
    }
    block.push(line);
  }
  const payload = payloadFromBlock(block);
  if (payload) yield payload;
}

type ParsedPayload = { type: "done" } | { type: "skip" } | {
  type: "chunk";
  value: Record<string, unknown>;
};

function parsePayload(payload: string): ParsedPayload {
  if (payload.trim() === "[DONE]") return { type: "done" };
  const envelope = object(tryParseJson(payload));
  if (!envelope) throw new Error("Qoder SSE returned invalid JSON");
  const status = number(
    envelope.statusCodeValue ?? envelope.status_code_value ??
      (typeof envelope.statusCode === "number" ? envelope.statusCode : null),
  );
  if (status !== null && status !== 200) {
    throw upstreamError(status, envelope.body ?? envelope);
  }

  let body: unknown = envelope.body === undefined ? envelope : envelope.body;
  if (typeof body === "string") {
    if (body.trim() === "[DONE]") return { type: "done" };
    const nested = tryParseJson(body);
    if (nested !== null) body = nested;
    else if (body.trim().startsWith("{") || body.trim().startsWith("[")) {
      throw new Error("Qoder SSE envelope body returned invalid JSON");
    } else {
      body = { text: body };
    }
  }
  const chunk = object(body);
  if (!chunk) return { type: "skip" };
  const failure = chunkFailure(chunk);
  if (failure) throw failure;
  return { type: "chunk", value: chunk };
}

function contentText(value: unknown): string | null {
  if (typeof value === "string") return value;
  if (Array.isArray(value)) {
    const parts = value.flatMap((item) => {
      if (typeof item === "string") return [item];
      const part = object(item);
      if (!part || (part.type !== undefined && part.type !== "text")) return [];
      const value = rawText(part.text ?? part.content);
      return value === null ? [] : [value];
    });
    return parts.length > 0 ? parts.join("") : null;
  }
  const part = object(value);
  if (!part) return null;
  return rawText(part.text ?? part.content);
}

function firstChoice(
  chunk: Record<string, unknown>,
): Record<string, unknown> | null {
  return Array.isArray(chunk.choices) ? object(chunk.choices[0]) : null;
}

function streamText(value: unknown, snapshot: boolean): StreamText | null {
  const content = contentText(value);
  return content === null ? null : { text: content, snapshot };
}

function reasoningText(chunk: Record<string, unknown>): StreamText | null {
  const choice = firstChoice(chunk);
  const delta = object(choice?.delta) ?? object(chunk.delta);
  const fromDelta = streamText(
    delta?.reasoning_content ?? delta?.reasoning,
    false,
  );
  if (fromDelta !== null) return fromDelta;
  const message = object(choice?.message) ?? object(chunk.message);
  return streamText(message?.reasoning_content ?? message?.reasoning, true) ??
    streamText(chunk.reasoning_content ?? chunk.reasoning, false);
}

function responseText(chunk: Record<string, unknown>): StreamText | null {
  const choice = firstChoice(chunk);
  const delta = object(choice?.delta) ?? object(chunk.delta);
  const fromDelta = streamText(delta?.content ?? delta?.text, false);
  if (fromDelta !== null) return fromDelta;
  const message = object(choice?.message) ?? object(chunk.message);
  return streamText(message?.content ?? message?.text, true) ??
    streamText(chunk.content ?? chunk.delta ?? chunk.text, false);
}

function toolCalls(chunk: Record<string, unknown>): { values: unknown[]; snapshot: boolean } {
  const choice = firstChoice(chunk);
  const delta = object(choice?.delta) ?? object(chunk.delta);
  if (Array.isArray(delta?.tool_calls)) return { values: delta.tool_calls, snapshot: false };
  const message = object(choice?.message) ?? object(chunk.message);
  if (Array.isArray(message?.tool_calls)) return { values: message.tool_calls, snapshot: true };
  return { values: Array.isArray(chunk.tool_calls) ? chunk.tool_calls : [], snapshot: false };
}

function updateTools(
  chunk: Record<string, unknown>,
  stream: ModelStream,
): void {
  const { values, snapshot } = toolCalls(chunk);
  for (const [position, raw] of values.entries()) {
    const value = object(raw);
    if (!value) continue;
    const index = toolIndex(value.index, position);
    const fn = object(value.function) ?? value;
    const rawArguments = fn.arguments;
    const fragment = rawText(rawArguments) ??
      (rawArguments === undefined ? null : JSON.stringify(rawArguments));
    stream.tool(
      index,
      rawText(value.id ?? value.call_id),
      rawText(fn.name),
      fragment === null ? null : { text: fragment, snapshot },
    );
  }
}

function processChunk(
  chunk: Record<string, unknown>,
  stream: ModelStream,
): void {
  if (chunk.usage !== undefined && chunk.usage !== null) {
    stream.setUsage(chunk.usage);
  }
  const reasoning = reasoningText(chunk);
  if (reasoning !== null) stream.reasoning(reasoning);
  const visible = responseText(chunk);
  if (visible !== null) stream.text(visible);
  updateTools(chunk, stream);
  const choice = firstChoice(chunk);
  stream.setFinish(choice?.finish_reason ?? chunk.finish_reason);
}

async function readBody(lines: AsyncIterable<string>): Promise<string> {
  const body: string[] = [];
  for await (const line of lines) body.push(line);
  return body.join("\n");
}

function validateMergedBody(
  body: Record<string, JsonValue>,
  generated: Record<string, JsonValue>,
  maxOutputTokens: number | null,
): void {
  for (const name of ["session_id", "request_set_id"]) {
    if (body[name] !== generated[name]) {
      throw new Error(`model extra params cannot replace ${name}`);
    }
  }
  const parameters = object(body.parameters);
  if (!parameters) throw new Error("Qoder parameters must remain an object");
  const value = parameters.max_tokens;
  if (value === undefined) return;
  if (typeof value !== "number" || !Number.isInteger(value) || value <= 0) {
    throw new Error("Qoder parameters.max_tokens must be a positive integer");
  }
  if (maxOutputTokens !== null && value > maxOutputTokens) {
    throw new Error("Qoder parameters.max_tokens exceeds the configured output limit");
  }
}

/** 执行一轮 agent 对话并发出归一化事件;失败抛 `QoderChatError`。 */
export async function streamQoderChat(
  input: {
    model: ModelSnapshot;
    request: LlmRequest;
    data: AccountData;
    extraParams?: Record<string, JsonValue> | null;
  },
  output: ProviderOutput,
  context: PluginContext,
): Promise<void> {
  const identity = requestIdentity(input.request);
  const generated = buildRequestBody(input.model, input.request, input.data, identity);
  const merged = applyPluginExtraParams(generated, input.extraParams);
  validateMergedBody(merged, generated, input.request.maxOutputTokens);
  const body = qoderEncode(JSON.stringify(merged));
  const session = await cosySession({
    uid: input.data.userId ?? "",
    name: input.data.userName ?? "",
    organizationId: input.data.profile?.organizationId ?? "",
    organizationName: input.data.profile?.organizationName ?? "",
    userType: input.data.userType ?? "",
    accessToken: input.data.accessToken,
    refreshToken: input.data.refreshToken ?? "",
  });

  let failure: Error | null = null;
  let response: Awaited<ReturnType<PluginContext["network"]["stream"]>> | null = null;
  for (const host of HOSTS) {
    const url = host + CHAT_PATH;
    const signed = session.sign(body, url);
    try {
      response = await context.network.stream(url, {
        purpose: "model",
        extraParamsApplied: true,
        method: "POST",
        headers: {
          ...signed.headers,
          accept: "text/event-stream",
          "cache-control": "no-cache",
          "x-model-key": input.model.id,
          "x-model-source": "system",
          "x-request-id": identity.requestId,
          "x-session-id": identity.sessionId,
        },
        body,
      });
      break;
    } catch (error) {
      failure = error instanceof Error ? error : new Error(String(error));
    }
  }
  if (!response) throw failure ?? new Error("Qoder gateway is unreachable");

  if (!isSuccess(response.status)) {
    const error = upstreamError(
      response.status,
      await readBody(response.lines),
    );
    throw new QoderChatError(
      error.status,
      error.message,
      error.retryAfterMs ?? retryAfterHeader(response.headers),
      response.status === 401 || response.status === 403,
    );
  }

  const stream = new ModelStream(output);
  let sawDone = false;
  try {
    for await (const payload of ssePayloads(response.lines)) {
      const parsed = parsePayload(payload);
      if (parsed.type === "done") {
        sawDone = true;
        break;
      }
      if (parsed.type === "chunk") processChunk(parsed.value, stream);
    }
  } catch (error) {
    // 网关也会在 200 流内报 "Login expired":凭证类失败标记为可换令牌重试一次。
    if (
      error instanceof QoderChatError && isAuthenticationError(error) &&
      !error.message.toLowerCase().includes("timeout")
    ) {
      throw new QoderChatError(
        error.status,
        error.message,
        error.retryAfterMs,
        true,
      );
    }
    throw error;
  }
  stream.end("Qoder", sawDone);
}

export function isAuthenticationError(error: QoderChatError): boolean {
  const message = error.message.toLowerCase();
  return error.status === 401 || error.status === 403 || error.status === 105 ||
    message.includes("login expired") || message.includes("invalid token") ||
    message.includes("token expired") || message.includes("unauthorized") ||
    (message.includes("timeout") &&
      (error.status === null || error.status < 500));
}

export function isQuotaError(error: QoderChatError): boolean {
  const message = error.message.toLowerCase();
  return error.status === 429 || message.includes("exceed_quota") ||
    message.includes("quota exceeded") || message.includes("quota_exceeded");
}

export function isQueuedError(error: QoderChatError): boolean {
  const message = error.message.toLowerCase();
  return message.includes("duplicate") || message.includes("model queued") ||
    message.includes("model is queued") || message.includes("10605") ||
    message.includes('"isqueued":true');
}
