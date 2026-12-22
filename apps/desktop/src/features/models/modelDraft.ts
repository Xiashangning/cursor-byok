import type {
  HeaderTargetMap,
  Model,
  ModelDiscoveryInput,
  ModelEditorDefaults,
  ModelTargetInput,
} from "../../shared/api";
import { parseTokenCount } from "../../shared/utils/modelDefaults.ts";

export type DraftSecretOperation =
  | { op: "preserve" }
  | { op: "replace"; value: string };

/** Per-header decision while the raw JSON text is edited. Keys are lowercased
 *  header names; the value snapshot detects explicit value edits without
 *  inferring preserve semantics from the redaction marker. */
export type DraftHeaderEntry = {
  state: "preserve" | "replace";
  value: string;
};

export type CursorModelDraftModel = Omit<ModelTargetInput, "api_key" | "custom_headers">;

export type CursorModelDraft = {
  model: CursorModelDraftModel;
  openAIExtraParamsText: string;
  customHeadersText: string;
  headerState: Record<string, DraftHeaderEntry>;
  apiKey: DraftSecretOperation;
  /** Raw axis text while typing; absent drafts display canonical model values. */
  effortOptionsText?: string;
  contextOptionsText?: string;
};

export function headerStateFromValues(
  values: Record<string, string>,
  state: DraftHeaderEntry["state"],
): Record<string, DraftHeaderEntry> {
  return Object.fromEntries(
    Object.entries(values).map(([name, value]) => [name.toLowerCase(), { state, value }]),
  );
}

/** 编辑加载：忠实透传已保存的轴、默认值与 Headers，不在加载阶段改写。 */
export function draftFromModel(model: Model): CursorModelDraft {
  const {
    model_hash: _hash,
    created_at_ms: _created,
    updated_at_ms: _updated,
    api_key: _apiKey,
    custom_headers: customHeaders,
    ...input
  } = model;
  return {
    model: {
      ...input,
      effort_options: [...model.effort_options],
      context_options: [...model.context_options],
      openai_extra_params: { ...model.openai_extra_params },
    },
    openAIExtraParamsText: JSON.stringify(model.openai_extra_params, null, 2),
    customHeadersText: JSON.stringify(customHeaders, null, 2),
    headerState: headerStateFromValues(customHeaders, "preserve"),
    apiKey: { op: "preserve" },
  };
}

/** 新建模型：服务端模板作为初始值，API Key 从显式 replace（空值）开始。 */
export function draftFromDefaults(defaults: ModelEditorDefaults): CursorModelDraft {
  const { custom_headers: customHeaders, ...model } = defaults;
  return {
    model: {
      display_name: "",
      ...model,
      effort_options: [...defaults.effort_options],
      context_options: [...defaults.context_options],
      openai_extra_params: { ...defaults.openai_extra_params },
    },
    openAIExtraParamsText: JSON.stringify(defaults.openai_extra_params, null, 2),
    customHeadersText: JSON.stringify(customHeaders, null, 2),
    headerState: headerStateFromValues(customHeaders, "replace"),
    apiKey: { op: "replace", value: "" },
  };
}

/** 复制模型：只生成本地预填草稿，密钥与 Headers 保持从源模型 preserve。 */
export function duplicateDraft(model: Model, displayName: string, sortOrder: number): CursorModelDraft {
  const draft = draftFromModel(model);
  return {
    ...draft,
    model: {
      ...draft.model,
      display_name: displayName,
      sort_order: sortOrder,
      model_id: "",
    },
  };
}

export function applyApiKeyInput(
  draft: CursorModelDraft,
  value: string,
  hasSource: boolean,
): CursorModelDraft {
  if (hasSource && value === "") return { ...draft, apiKey: { op: "preserve" } };
  return { ...draft, apiKey: { op: "replace", value } };
}

function apiKeyOperation(apiKey: DraftSecretOperation): DraftSecretOperation {
  return apiKey.op === "preserve"
    ? { op: "preserve" }
    : { op: "replace", value: apiKey.value.trim() };
}

function isPreservedHeader(
  entry: DraftHeaderEntry | undefined,
  value: string,
): entry is DraftHeaderEntry {
  return entry?.state === "preserve" && entry.value === value;
}

export function applyCustomHeadersText(draft: CursorModelDraft, text: string): CursorModelDraft {
  return { ...draft, customHeadersText: text, headerState: applyHeaderStateText(draft.headerState, text) };
}

export function applyHeaderStateText(
  headerState: Record<string, DraftHeaderEntry>,
  text: string,
): Record<string, DraftHeaderEntry> {
  const parsed = tryParseHeaderValues(text);
  return parsed ? updateHeaderState(headerState, parsed) : headerState;
}

function updateHeaderState(
  headerState: Record<string, DraftHeaderEntry>,
  parsed: Record<string, string>,
): Record<string, DraftHeaderEntry> {
  // Keep snapshots for removed rows too: removing and re-adding an untouched
  // stored header must stay preserve, while genuinely new names are replace.
  const next: Record<string, DraftHeaderEntry> = { ...headerState };
  for (const [name, value] of Object.entries(parsed)) {
    const key = name.toLowerCase();
    const existing = next[key];
    next[key] = isPreservedHeader(existing, value) ? existing : { state: "replace", value };
  }
  return next;
}

export function targetFromModel(model: Model): ModelTargetInput {
  const {
    model_hash: _hash,
    created_at_ms: _created,
    updated_at_ms: _updated,
    api_key: _apiKey,
    custom_headers: customHeaders,
    ...input
  } = model;
  return {
    ...input,
    effort_options: [...model.effort_options],
    context_options: [...model.context_options],
    openai_extra_params: { ...model.openai_extra_params },
    api_key: { op: "preserve" },
    custom_headers: Object.fromEntries(
      Object.keys(customHeaders).map((name) => [name, { op: "preserve" as const }]),
    ),
  };
}

export function draftInput(draft: CursorModelDraft, requireApiKey: boolean): ModelTargetInput {
  const displayName = draft.model.display_name.trim();
  const baseUrl = draft.model.base_url.trim();
  const modelId = draft.model.model_id.trim();
  const apiKey = apiKeyOperation(draft.apiKey);
  const apiKeyValue = apiKey.op === "replace" ? apiKey.value : "";
  if (!displayName) throw new Error(t("显示名称不能为空"));
  const missingKey = apiKey.op === "preserve"
    ? requireApiKey
    : !apiKeyValue;
  if (!baseUrl || missingKey || !modelId) throw new Error(t("服务器地址或完整请求 URL、API Key 和模型名称不能为空"));
  const target: ModelTargetInput = {
    sort_order: draft.model.sort_order,
    display_name: displayName,
    group_name: draft.model.group_name,
    base_url: baseUrl,
    use_full_url: draft.model.use_full_url,
    api_key: apiKey,
    tooltip_data: draft.model.tooltip_data.trim(),
    model_id: modelId,
    fast_model_id: draft.model.fast_model_id.trim(),
    default_context: draft.model.default_context,
    default_effort: draft.model.default_effort,
    effort_options: [...draft.model.effort_options],
    context_options: [...draft.model.context_options],
    openai_endpoint: draft.model.openai_endpoint,
    openai_extra_params_enabled: draft.model.openai_extra_params_enabled,
    openai_extra_params: parseObject(draft.openAIExtraParamsText, t("OpenAI 额外参数")),
    custom_headers_enabled: draft.model.custom_headers_enabled,
    custom_headers: headerTargets(draft),
    context_window_tokens: draft.model.context_window_tokens,
    max_completion_tokens: draft.model.max_completion_tokens,
    supports_images: draft.model.supports_images,
  };
  validateMaxCompletionTokens(target);
  // 空 effort/context 轴合法；非空 context 选项必须解析为正数 token。
  if (target.context_options.some((value) => !parseTokenCount(value))) {
    throw new Error(t("Context 选项必须是逗号分隔的 token 数，例如 200k, 1m"));
  }
  return target;
}

export function headerTargetsFromText(
  text: string,
  headerState: Record<string, DraftHeaderEntry>,
): HeaderTargetMap {
  const headers = parseHeaders(text);
  const target: HeaderTargetMap = {};
  for (const [name, value] of Object.entries(headers)) {
    target[name] = isPreservedHeader(headerState[name.toLowerCase()], value)
      ? { op: "preserve" }
      : value;
  }
  return target;
}

function headerTargets(draft: CursorModelDraft): HeaderTargetMap {
  return headerTargetsFromText(draft.customHeadersText, draft.headerState);
}

/** Builds the explicit discovery operation payload from the editor draft.
 *  Untouched stored credentials stay preserve; edited or typed values are
 *  literal replacements (including a literal redaction marker); removed
 *  headers are omitted; disabled custom headers are not parsed or sent. */
export function discoveryInput(
  draft: CursorModelDraft,
  modelHash: string | null,
): ModelDiscoveryInput {
  return {
    base_url: draft.model.base_url.trim(),
    api_key: apiKeyOperation(draft.apiKey),
    model_hash: modelHash,
    custom_headers_enabled: draft.model.custom_headers_enabled,
    custom_headers: draft.model.custom_headers_enabled ? headerTargets(draft) : {},
  };
}

function validateMaxCompletionTokens(target: ModelTargetInput): void {
  const value = target.max_completion_tokens;
  if (value === null) return;
  if (!Number.isSafeInteger(value) || value <= 0) {
    const label = t("最大输出 Token");
    throw new Error(t("{label} 必须是大于 0 的整数", { label }));
  }
}

export function parseHeaders(text: string): Record<string, string> {
  const parsed = parseObject(text, t("自定义 Headers"));
  if (Object.values(parsed).some((value) => typeof value !== "string")) throw new Error(t("自定义 Headers 的值必须都是字符串"));
  return parsed as Record<string, string>;
}

function tryParseHeaderValues(text: string): Record<string, string> | null {
  try {
    return parseHeaders(text);
  } catch {
    return null;
  }
}

export function parseObject(text: string, label: string): Record<string, unknown> {
  let parsed: unknown;
  try { parsed = JSON.parse(text || "{}"); } catch { throw new Error(t("{label} 必须是有效 JSON", { label })); }
  if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") throw new Error(t("{label} 必须是 JSON 对象", { label }));
  return parsed as Record<string, unknown>;
}
