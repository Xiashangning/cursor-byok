import { parseTokenCount } from "../../shared/utils/modelDefaults.ts";

// 轴默认派生与 server normalize_model_input（server/src/model/configuration.rs）逐条对齐：
// 桌面不发明自己的规则，编辑器显示与保存 payload 都从这两个函数取同一结果。

/** Effort：空轴合法且默认必为 null；非空轴保留轴上显式默认或轴级禁用 none/off（即使不在轴上），
 *  否则取轴首项（空轴清默认，轴外默认回轴首）。 */
export function effectiveEffortDefault(options: string[], requested: string | null): string | null {
  const axis = options.map((value) => value.trim().toLowerCase()).filter(Boolean);
  if (!axis.length) return null;
  const wanted = requested?.trim().toLowerCase() ?? "";
  const disabled = wanted === "none" || wanted === "off";
  return wanted && (disabled || axis.includes(wanted)) ? wanted : axis[0];
}

/**
 * Context：正数 context_window_tokens 优先；否则保留轴上显式默认（含 token 等值匹配），
 * 最后回退轴首项；无窗口且空轴为 null。
 */
export function effectiveContextDefault(options: string[], requested: string | null, windowTokens: number | null): string | null {
  const axis = options.map((value) => value.trim().toLowerCase()).filter(Boolean);
  if (windowTokens !== null && windowTokens > 0) {
    return axis.find((value) => parseTokenCount(value) === windowTokens) ?? String(windowTokens);
  }
  if (!axis.length) return null;
  const wanted = requested?.trim().toLowerCase() ?? "";
  if (wanted && axis.includes(wanted)) return wanted;
  const wantedTokens = wanted ? parseTokenCount(wanted) : null;
  if (wantedTokens) {
    const match = axis.find((value) => parseTokenCount(value) === wantedTokens);
    if (match) return match;
  }
  return axis[0];
}
