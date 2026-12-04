import type { Model, ModelInput } from "../../shared/api";
import { effectiveCustomHeaders, parseTokenCount } from "../../shared/utils/modelDefaults.ts";
import type { CursorModelDraft } from "./CursorModelEditor";
import { effectiveContextDefault, effectiveEffortDefault } from "./modelAxes.ts";

/** 编辑加载：忠实透传已保存的轴与默认值，不在加载阶段改写显式默认。 */
export function draftFromModel(model: Model): CursorModelDraft {
  const { model_hash: _hash, created_at_ms: _created, updated_at_ms: _updated, ...input } = model;
  return {
    providerId: `builtin/${model.type}`,
    model: {
      ...input,
      effort_options: [...model.effort_options],
      context_options: [...model.context_options],
    },
    openAIExtraParamsText: JSON.stringify(model.openai_extra_params, null, 2),
    customHeadersText: JSON.stringify(
      effectiveCustomHeaders(model.type, model.custom_headers_enabled, model.custom_headers),
      null,
      2,
    ),
    anthropicExtraParamsText: JSON.stringify(model.anthropic_extra_params, null, 2),
  };
}

export function draftInput(draft: CursorModelDraft, requireApiKey: boolean): ModelInput {
  const model = {
    ...draft.model,
    display_name: draft.model.display_name.trim(),
    base_url: draft.model.base_url.trim(),
    api_key: draft.model.api_key.trim(),
    tooltip_data: draft.model.tooltip_data.trim(),
    model_id: draft.model.model_id.trim(),
    fast_model_id: draft.model.fast_model_id.trim(),
    openai_extra_params: parseObject(draft.openAIExtraParamsText, t("OpenAI 额外参数")),
    custom_headers: parseHeaders(draft.customHeadersText),
    anthropic_extra_params: parseObject(draft.anthropicExtraParamsText, t("Anthropic 额外参数")),
  };
  if (!model.display_name) throw new Error(t("显示名称不能为空"));
  if (!model.base_url || (requireApiKey && !model.api_key) || !model.tooltip_data || !model.model_id) throw new Error(t("服务器地址或完整请求 URL、API Key、模型名称和备注不能为空"));
  validateOutputTokens(model);
  // 空 effort/context 轴合法（服务端存 [] + NULL）；非空 context 选项必须解析为正数 token。
  if (model.context_options.some((value) => !parseTokenCount(value))) throw new Error(t("Context 选项必须是逗号分隔的 token 数，例如 200k, 1m"));
  // 默认值按服务端契约派生：窗口优先于命名默认，空轴必为 null，轴外默认回轴首；
  // 只改显示名时显式默认按同一归一保留/回退，不因无关编辑锁死保存。
  model.default_effort = effectiveEffortDefault(model.effort_options, model.default_effort);
  model.default_context = effectiveContextDefault(model.context_options, model.default_context, model.context_window_tokens);
  return model;
}

export function validateOutputTokens(model: ModelInput): void {
  const positive = (value: unknown, label: string): number => {
    if (typeof value !== "number" || !Number.isSafeInteger(value) || value <= 0) {
      throw new Error(t("{label} 必须是大于 0 的整数", { label }));
    }
    return value;
  };
  for (const value of [model.max_completion_tokens, model.anthropic_max_tokens]) {
    if (value !== null) positive(value, t("最大输出 Token"));
  }
  if (model.thinking_budget_tokens !== null) positive(model.thinking_budget_tokens, t("思考预算 Token"));
  if (model.type !== "anthropic") return;

  const configured = model.anthropic_max_tokens ?? model.max_completion_tokens;
  const extra = model.anthropic_extra_params_enabled ? model.anthropic_extra_params : {};
  const extraMax = extra.max_tokens === undefined ? null : positive(extra.max_tokens, t("最大输出 Token"));
  // No universal Anthropic model limit exists in the configured-model contract.
  // Require an explicit field or the enabled max_tokens parameter, never guess.
  const max = positive(extraMax ?? configured, t("最大输出 Token"));
  if (configured !== null && extraMax !== null && extraMax > configured) {
    throw new Error(`${t("最大输出 Token")}: max_tokens ≤ ${configured}`);
  }
  const thinking = extra.thinking;
  const extraBudget = thinking && typeof thinking === "object" && "type" in thinking && thinking.type === "enabled"
    ? ("budget_tokens" in thinking ? thinking.budget_tokens : undefined) : null;
  for (const budget of [model.thinking_budget_tokens, extraBudget]) {
    if (budget === null) continue;
    const tokens = positive(budget, t("思考预算 Token"));
    if (tokens < 1024 || tokens >= max) {
      throw new Error(`${t("思考预算 Token")}: 1024 ≤ budget_tokens < ${max}`);
    }
  }
}

export function parseHeaders(text: string): Record<string, string> {
  const parsed = parseObject(text, t("自定义 Headers"));
  if (Object.values(parsed).some((value) => typeof value !== "string")) throw new Error(t("自定义 Headers 的值必须都是字符串"));
  return parsed as Record<string, string>;
}

export function parseObject(text: string, label: string): Record<string, unknown> {
  let parsed: unknown;
  try { parsed = JSON.parse(text || "{}"); } catch { throw new Error(t("{label} 必须是有效 JSON", { label })); }
  if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") throw new Error(t("{label} 必须是 JSON 对象", { label }));
  return parsed as Record<string, unknown>;
}
