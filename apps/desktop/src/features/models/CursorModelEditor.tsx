import { useRef, useState } from "react";
import type { ModelInput, ModelType } from "../../shared/api";
import { defaultContextOptions, defaultCustomHeadersText, defaultEffortOptions, effectiveCustomHeaders, formatOptions, parseOptions } from "../../shared/utils/modelDefaults";
import { modelTooltipMarkdown } from "./modelTooltip";
import { ModelDetailsFields, type ModelDetailsValue } from "./ModelDetailsFields";
import { Button } from "../../shared/ui/Button";
import { Checkbox } from "../../shared/ui/Checkbox";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import { Combobox, Select, type ComboboxHandle } from "../../shared/ui/Select";
import { claudeIcon, openAiIcon } from "../../shared/ui/icons";
import styles from "./CursorSettings.module.scss";

export type CursorModelDraft = {
  providerId: string;
  model: ModelInput;
  openAIExtraParamsText: string;
  customHeadersText: string;
  anthropicExtraParamsText: string;
};

export const emptyCursorModelDraft = (): CursorModelDraft => ({
  providerId: "builtin/openai",
  model: {
    sort_order: 0,
    display_name: "",
    group_name: null,
    type: "openai",
    base_url: "",
    use_full_url: false,
    api_key: "",
    tooltip_data: "",
    model_id: "",
    fast_model_id: "",
    default_context: null,
    default_effort: null,
    effort_options: [...defaultEffortOptions],
    context_options: [...defaultContextOptions],
    openai_endpoint: "/v1/responses",
    openai_extra_params_enabled: false,
    openai_extra_params: {},
    custom_headers_enabled: false,
    custom_headers: {},
    anthropic_extra_params_enabled: false,
    anthropic_extra_params: {},
    context_window_tokens: null,
    max_completion_tokens: null,
    anthropic_max_tokens: null,
    thinking_budget_tokens: null,
    supports_images: false,
  },
  openAIExtraParamsText: "{}",
  customHeadersText: defaultCustomHeadersText,
  anthropicExtraParamsText: "{}",
});

export function CursorModelEditor({ draft, modelOptions, discovering, editingExisting, onChange, onDiscover }: {
  draft: CursorModelDraft;
  modelOptions: string[];
  discovering: boolean;
  editingExisting: boolean;
  onChange: (draft: CursorModelDraft) => void;
  onDiscover: () => Promise<boolean>;
}) {
  const modelCombobox = useRef<ComboboxHandle>(null);
  // 选项输入框在编辑期间保留用户原文，失焦时才归一为「逗号加空格」的规范文本，
  // 与插件模型编辑页一致：输入中途不会被重写，粘贴列表仍会立即按原文落库。
  const [effortText, setEffortText] = useState<string | null>(null);
  const [contextText, setContextText] = useState<string | null>(null);
  const setModel = (patch: Partial<ModelInput>) => onChange({ ...draft, model: { ...draft.model, ...patch } });
  const setType = (type: ModelType) => {
    onChange({
      ...draft,
      providerId: `builtin/${type}`,
      model: {
        ...draft.model,
        type,
        openai_endpoint: type === "openai" ? (draft.model.openai_endpoint || "/v1/responses") : "",
      },
      customHeadersText: JSON.stringify(effectiveCustomHeaders(
        type,
        draft.model.custom_headers_enabled,
        draft.model.custom_headers,
      ), null, 2),
    });
  };
  const numberValue = (value: string) => value === "" ? null : Math.trunc(Number(value));
  const numberText = (value: number | null) => value === null ? "" : String(value);
  const details: ModelDetailsValue = {
    fastModelId: draft.model.fast_model_id,
    displayName: draft.model.display_name,
    tooltip: draft.model.tooltip_data,
    supportsImages: draft.model.supports_images,
    effortOptionsText: effortText ?? formatOptions(draft.model.effort_options),
    contextOptionsText: contextText ?? formatOptions(draft.model.context_options),
    defaultEffort: draft.model.default_effort,
    defaultContext: draft.model.default_context,
    maxOutputTokensText: numberText(draft.model.type === "openai" ? draft.model.max_completion_tokens : draft.model.anthropic_max_tokens),
    thinkingBudgetText: numberText(draft.model.thinking_budget_tokens),
    customHeadersEnabled: draft.model.custom_headers_enabled,
    customHeadersText: draft.customHeadersText,
    extraParamsEnabled: draft.model.type === "openai" ? draft.model.openai_extra_params_enabled : draft.model.anthropic_extra_params_enabled,
    extraParamsText: draft.model.type === "openai" ? draft.openAIExtraParamsText : draft.anthropicExtraParamsText,
  };
  const patchDetails = (patch: Partial<ModelDetailsValue>) => {
    const model: Partial<ModelInput> = {};
    if (patch.fastModelId !== undefined) model.fast_model_id = patch.fastModelId;
    if (patch.displayName !== undefined) model.display_name = patch.displayName;
    if (patch.tooltip !== undefined) model.tooltip_data = patch.tooltip;
    if (patch.supportsImages !== undefined) model.supports_images = patch.supportsImages;
    if (patch.defaultEffort !== undefined) model.default_effort = patch.defaultEffort;
    if (patch.defaultContext !== undefined) model.default_context = patch.defaultContext;
    if (patch.thinkingBudgetText !== undefined) model.thinking_budget_tokens = numberValue(patch.thinkingBudgetText);
    if (patch.customHeadersEnabled !== undefined) model.custom_headers_enabled = patch.customHeadersEnabled;
    if (patch.maxOutputTokensText !== undefined) {
      if (draft.model.type === "openai") model.max_completion_tokens = numberValue(patch.maxOutputTokensText);
      else model.anthropic_max_tokens = numberValue(patch.maxOutputTokensText);
    }
    if (patch.extraParamsEnabled !== undefined) {
      if (draft.model.type === "openai") model.openai_extra_params_enabled = patch.extraParamsEnabled;
      else model.anthropic_extra_params_enabled = patch.extraParamsEnabled;
    }
    if (patch.effortOptionsText !== undefined) {
      setEffortText(patch.effortOptionsText);
      model.effort_options = parseOptions(patch.effortOptionsText);
    }
    if (patch.contextOptionsText !== undefined) {
      setContextText(patch.contextOptionsText);
      model.context_options = parseOptions(patch.contextOptionsText);
    }
    const next: CursorModelDraft = { ...draft, model: { ...draft.model, ...model } };
    if (patch.customHeadersText !== undefined) next.customHeadersText = patch.customHeadersText;
    if (patch.extraParamsText !== undefined) {
      if (draft.model.type === "openai") next.openAIExtraParamsText = patch.extraParamsText;
      else next.anthropicExtraParamsText = patch.extraParamsText;
    }
    onChange(next);
  };
  // 编辑已有模型时密钥在编辑器里是脱敏占位符,发现请求由服务端从存储回填
  const canDiscover = Boolean(draft.model.base_url.trim() && (draft.model.api_key.trim() || editingExisting));
  const discoverModels = async () => {
    if (await onDiscover()) modelCombobox.current?.openAll();
  };
  const requestUrlPlaceholder = draft.model.use_full_url
    ? draft.model.type === "anthropic"
      ? "https://api.anthropic.com/v1/messages"
      : draft.model.openai_endpoint === "/v1/chat/completions"
        ? "https://api.openai.com/v1/chat/completions"
        : "https://api.openai.com/v1/responses"
    : draft.model.type === "anthropic"
      ? "https://api.anthropic.com"
      : "https://api.openai.com";

  const providerOptions = [
    { value: "builtin/openai", label: "OpenAI", icon: openAiIcon },
    { value: "builtin/anthropic", label: "Anthropic", icon: claudeIcon },
  ];
  const setProvider = (providerId: string) => {
    if (providerId === "builtin/openai") setType("openai");
    if (providerId === "builtin/anthropic") setType("anthropic");
  };

  return <div className={styles.editor}>
    <div className={styles.grid}>
      <FormField label={t("模型类型")}><Select ariaLabel={t("模型类型")} value={draft.providerId} options={providerOptions} onChange={setProvider} /></FormField>
      {draft.model.type === "openai" && <FormField label={t("请求协议")} hint={t("只改变请求与响应格式，不改变请求地址。")}> <Select ariaLabel={t("请求协议")} value={draft.model.openai_endpoint} options={[
        { value: "/v1/responses", label: "Responses API" },
        { value: "/v1/chat/completions", label: "Chat Completions API" },
      ]} onChange={(openai_endpoint) => setModel({ openai_endpoint })} /></FormField>}

      <div className={styles.urlField}>
        <FormField label={draft.model.use_full_url ? t("完整请求 URL") : t("服务器地址")} hint={draft.model.use_full_url ? t("系统会原样使用此地址，不追加或修改请求路径。") : t("系统会根据请求协议自动追加标准端点路径。")}> <TextInput placeholder={requestUrlPlaceholder} value={draft.model.base_url} onChange={(event) => setModel({ base_url: event.target.value })} /></FormField>
        <Checkbox checked={draft.model.use_full_url} label={t("使用完整请求地址")} onChange={(use_full_url) => setModel({ use_full_url })} />
      </div>
      <FormField label="API Key" hint={editingExisting ? t("占位符表示已保存；输入新值即可替换。") : t("访问模型服务所需的密钥。")}> <SecretTextInput placeholder="sk-xxxxxx" autoComplete="off" value={draft.model.api_key} onChange={(event) => setModel({ api_key: event.target.value })} /></FormField>

      <FormField label={t("模型名称")} hint={t("可直接输入，或从接口读取模型列表。")}><Combobox ref={modelCombobox} value={draft.model.model_id} options={modelOptions} placeholder="gpt-5" append={<Button className={styles.discoverButton} disabled={discovering || !canDiscover} onClick={() => void discoverModels()}>{discovering ? t("获取中…") : t("获取模型")}</Button>} onChange={(model_id) => setModel({ model_id, display_name: draft.model.display_name || model_id })} /></FormField>
      <ModelDetailsFields
        kind={draft.model.type}
        value={details}
        tooltipPreview={modelTooltipMarkdown(draft.model.display_name, draft.model.tooltip_data)}
        contextWindowTokens={draft.model.context_window_tokens}
        onChange={patchDetails}
      />
    </div>
  </div>;
}

