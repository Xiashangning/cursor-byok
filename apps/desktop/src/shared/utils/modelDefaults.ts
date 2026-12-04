import type { ModelType } from "../api";

export const defaultCustomHeaders = {
  "User-Agent": "codex_cli_rs/0.172.0 (external, cli)",
  "originator": "codex_cli_rs",
};

export const defaultAnthropicCustomHeaders = {
  "User-Agent": "claude-cli/2.1.332 (external, cli)",
  "x-app": "cli",
};

export const defaultCustomHeadersText = JSON.stringify(defaultCustomHeaders, null, 2);

export function defaultHeadersForModelType(type: ModelType): Record<string, string> {
  return { ...(type === "anthropic" ? defaultAnthropicCustomHeaders : defaultCustomHeaders) };
}

export function mergeHeaders(
  defaults: Record<string, string>,
  overrides: Record<string, string>,
): Record<string, string> {
  const merged = { ...defaults };
  for (const [name, value] of Object.entries(overrides)) {
    const existing = Object.keys(merged).find((candidate) => candidate.toLowerCase() === name.toLowerCase());
    if (existing) delete merged[existing];
    merged[name] = value;
  }
  return merged;
}

export function effectiveCustomHeaders(
  type: ModelType,
  enabled: boolean,
  customHeaders: Record<string, string>,
): Record<string, string> {
  return mergeHeaders(defaultHeadersForModelType(type), enabled ? customHeaders : {});
}

export const defaultEffortOptions = ["low", "medium", "high", "xhigh", "max"];

export const defaultContextOptions = ["200k", "356k", "800k", "1m"];

export function parseOptions(value: string): string[] {
  return [...new Set(value.split(",").map((item) => item.trim()).filter(Boolean))];
}

/** 选项列表的规范文本:与内置模型编辑器的输入框一致,用逗号加空格分隔。 */
export function formatOptions(options: string[]): string {
  return options.join(", ");
}

/** 默认档位归一:当前值落在轴上则保留,否则取轴第一项;轴空为 ""。 */
export function axisDefault(options: string[], current: string): string {
  return options.includes(current) ? current : options[0] ?? "";
}

/** 与 server 端 parse_token_count 一致：支持 200k / 1m / 裸数字。 */
export function parseTokenCount(value: string): number | null {
  const match = /^(\d+)([km])?$/i.exec(value.trim());
  if (!match) return null;
  const unit = match[2]?.toLowerCase();
  const multiplier = unit === "k" ? 1_000 : unit === "m" ? 1_000_000 : 1;
  return Number(match[1]) * multiplier;
}

/** 与 server 端 format_token_count 一致。 */
export function formatTokenCount(tokens: number): string {
  if (tokens >= 1_000_000 && tokens % 1_000_000 === 0) return `${tokens / 1_000_000}m`;
  if (tokens >= 1_000 && tokens % 1_000 === 0) return `${tokens / 1_000}k`;
  return String(tokens);
}
