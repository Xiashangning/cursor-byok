export function parseOptions(value: string): string[] {
  return [...new Set(value.split(",").map((item) => item.trim()).filter(Boolean))];
}

/** 选项列表的规范文本:与内置模型编辑器的输入框一致,用逗号加空格分隔。 */
export function formatOptions(options: string[]): string {
  return options.join(", ");
}

export function effectiveEffortDefault(options: string[], requested: string | null): string | null {
  if (!options.length) return null;
  const wanted = (requested ?? "").trim().toLowerCase();
  if (wanted === "none" || wanted === "off") return wanted;
  const match = options.find((option) => option.trim().toLowerCase() === wanted);
  return match ?? options[0];
}

export function effectiveContextDefault(options: string[], requested: string | null, windowTokens: number | null): string | null {
  if (windowTokens != null && windowTokens > 0) {
    return options.find((option) => parseTokenCount(option) === windowTokens) ?? String(windowTokens);
  }
  if (!options.length) return null;
  const wanted = (requested ?? "").trim().toLowerCase();
  if (wanted) {
    const match = options.find((option) => option.trim().toLowerCase() === wanted);
    if (match) return match;
    const tokens = parseTokenCount(wanted);
    if (tokens) {
      const byTokens = options.find((option) => parseTokenCount(option) === tokens);
      if (byTokens) return byTokens;
    }
  }
  return options[0];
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
