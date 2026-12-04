/**
 * 插件自研协议共用的流状态机。
 *
 * 上游把文本、思考、工具参数拆成不同帧,但宿主只认归一化事件;
 * 这里统一块边界、快照差分、usage 与终止原因,避免每个插件各写一套。
 */
import type { ModelEvent, ModelUsage, ProviderOutput } from "./provider.ts";
import { number, object } from "./json.ts";

export type StreamText = {
  text: string;
  /** true 表示这是累计快照而不是增量;只补发新增后缀。 */
  snapshot: boolean;
};

type ToolState = {
  callId: string;
  name: string;
  arguments: string;
  emitted: number;
  started: boolean;
};

/** 上游重发完整片段时去重;否则按增量拼接。 */
function mergeFragment(current: string, fragment: string): string {
  if (current === fragment) return current;
  if (fragment.length >= current.length) {
    if (current.length === 0 || fragment.startsWith(current)) return fragment;
  } else if (current.endsWith(fragment)) {
    return current;
  }
  return current + fragment;
}

/** 工具调用的稳定序号;缺失时退回帧内位置。 */
export function toolIndex(value: unknown, fallback: number): number {
  return Math.max(0, Math.floor(number(value) ?? fallback));
}

function tokenCount(value: unknown): number | null {
  const count = number(value);
  return count === null ? null : Math.max(0, Math.floor(count));
}

/** 归一化 OpenAI 形状的 usage,兼容 chat 与 responses 两套字段。 */
function usageEvent(value: unknown): ModelEvent {
  const usage = object(value) ?? {};
  const prompt = object(usage.prompt_tokens_details ?? usage.input_tokens_details);
  const completion = object(usage.completion_tokens_details ?? usage.output_tokens_details);
  const modelUsage: ModelUsage = {
    inputTokens: tokenCount(usage.prompt_tokens ?? usage.input_tokens),
    outputTokens: tokenCount(usage.completion_tokens ?? usage.output_tokens),
    totalTokens: tokenCount(usage.total_tokens),
    cacheReadTokens: tokenCount(
      prompt?.cached_tokens ?? usage.cache_read_tokens ?? usage.cache_read_input_tokens,
    ),
    cacheWriteTokens: tokenCount(
      prompt?.cache_write_tokens ?? usage.cache_write_tokens ?? usage.cache_creation_input_tokens,
    ),
    reasoningTokens: tokenCount(completion?.reasoning_tokens ?? usage.reasoning_tokens),
  };
  return { type: "usage", usage: modelUsage };
}

/** 上游 finish_reason → 宿主终止原因;未知值按是否有工具调用收尾。 */
function finishReason(
  value: unknown,
  hasTools: boolean,
): "stop" | "length" | "tool-use" | null {
  if (typeof value !== "string") return null;
  if (value === "tool_calls" || value === "function_call" || value === "tool-use") {
    return "tool-use";
  }
  if (value === "length" || value === "max_tokens") return "length";
  if (value === "stop" || value === "end" || value === "end_turn" || value === "content_filter") {
    return "stop";
  }
  return hasTools ? "tool-use" : "stop";
}

/** Retry-After 头:秒数或 HTTP 日期,统一为毫秒。 */
export function retryAfterHeader(headers: Record<string, string>): number | null {
  const key = Object.keys(headers).find((candidate) => candidate.toLowerCase() === "retry-after");
  const value = key ? headers[key] : null;
  if (!value) return null;
  const seconds = Number(value);
  if (Number.isFinite(seconds) && seconds >= 0) return seconds * 1000;
  const date = Date.parse(value);
  return Number.isFinite(date) ? Math.max(0, date - Date.now()) : null;
}

function deltaOf(current: string, next: StreamText): string {
  if (next.text === "") return "";
  // 快照帧携带累计文本:只发新增后缀;长度守卫让前缀检查保持廉价。
  if (
    next.snapshot && current !== "" && next.text.length >= current.length &&
    next.text.startsWith(current)
  ) {
    return next.text.slice(current.length);
  }
  return next.text;
}

export class ModelStream {
  private textOpen = false;
  private thinkingOpen = false;
  private textValue = "";
  private reasoningValue = "";
  private readonly tools = new Map<number, ToolState>();
  private usage: ModelEvent | null = null;
  private finish: "stop" | "length" | "tool-use" | null = null;

  constructor(private readonly output: ProviderOutput) {}

  private closeThinking(): void {
    if (!this.thinkingOpen) return;
    this.thinkingOpen = false;
    this.output.emit({ type: "thinking-end" });
  }

  private closeText(): void {
    if (!this.textOpen) return;
    this.textOpen = false;
    this.output.emit({ type: "text-end" });
  }

  reasoning(value: StreamText): void {
    const delta = deltaOf(this.reasoningValue, value);
    if (delta === "") return;
    this.closeText();
    if (!this.thinkingOpen) {
      this.thinkingOpen = true;
      this.output.emit({ type: "thinking-start" });
    }
    this.reasoningValue += delta;
    this.output.emit({ type: "thinking-delta", text: delta });
  }

  text(value: StreamText): void {
    const delta = deltaOf(this.textValue, value);
    if (delta === "") return;
    this.closeThinking();
    if (!this.textOpen) {
      this.textOpen = true;
      this.output.emit({ type: "text-start" });
    }
    this.textValue += delta;
    this.output.emit({ type: "text-delta", text: delta });
  }

  /** 参数按显式 delta/snapshot 合并;callId/name 迟到时可在后续帧补齐。 */
  tool(index: number, callId: string | null, name: string | null, fragment: StreamText | null): void {
    let tool = this.tools.get(index);
    if (!tool) {
      tool = { callId: "", name: "", arguments: "", emitted: 0, started: false };
      this.tools.set(index, tool);
    }
    if (callId) tool.callId = mergeFragment(tool.callId, callId);
    if (name) tool.name = mergeFragment(tool.name, name);
    if (fragment !== null) tool.arguments += deltaOf(tool.arguments, fragment);
    if (!tool.started && tool.name && tool.callId) {
      this.closeThinking();
      this.closeText();
      tool.started = true;
      this.output.emit({ type: "tool-call-start", index, callId: tool.callId, name: tool.name });
    }
    if (tool.started && tool.emitted < tool.arguments.length) {
      this.output.emit({
        type: "tool-call-arguments-delta",
        index,
        delta: tool.arguments.slice(tool.emitted),
      });
      tool.emitted = tool.arguments.length;
    }
  }

  setUsage(value: unknown): void {
    this.usage = usageEvent(value);
  }

  setFinish(value: unknown): void {
    const finish = finishReason(value, this.tools.size > 0);
    if (finish !== null) this.finish = finish;
  }

  /**
   * 收尾:关闭所有块,补发未启动的工具,发出 usage 与 done。
   * 空响应和缺少终止原因都按失败处理,不伪造成功。
   */
  end(provider: string, sawDone: boolean): void {
    this.closeThinking();
    this.closeText();
    for (const [index, tool] of this.tools) {
      if (!tool.started) {
        if (!tool.name) throw new Error(`${provider} tool call is missing name`);
        tool.callId ||= `call-${index}`;
        tool.started = true;
        this.output.emit({ type: "tool-call-start", index, callId: tool.callId, name: tool.name });
        if (tool.arguments) {
          this.output.emit({ type: "tool-call-arguments-delta", index, delta: tool.arguments });
        }
      }
      this.output.emit({ type: "tool-call-end", index });
    }
    if (this.usage !== null) this.output.emit(this.usage);
    const sawContent = this.textValue !== "" || this.reasoningValue !== "" || this.tools.size > 0;
    if (!sawContent && this.usage === null) {
      throw new Error(`${provider} stream returned an empty response`);
    }
    const reason = this.finish ??
      (sawDone ? (this.tools.size > 0 ? "tool-use" : "stop") : null);
    if (reason === null) throw new Error(`${provider} stream ended without finish_reason`);
    this.output.emit({ type: "done", reason });
  }
}
