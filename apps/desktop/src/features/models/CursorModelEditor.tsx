import { useRef } from "react";
import { formatOptions, parseOptions } from "../../shared/utils/modelDefaults";
import { modelTooltipMarkdown } from "./modelTooltip";
import { applyApiKeyInput, applyCustomHeadersText, type CursorModelDraft } from "./modelDraft";
import { ModelDetailsFields, type ModelDetailsValue } from "./ModelDetailsFields";
import { Button } from "../../shared/ui/Button";
import { Checkbox } from "../../shared/ui/Checkbox";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import { Combobox, Select, type ComboboxHandle } from "../../shared/ui/Select";
import styles from "./CursorSettings.module.scss";

export function CursorModelEditor({ draft, modelOptions, discovering, editingExisting, onChange, onDiscover }: {
  draft: CursorModelDraft;
  modelOptions: string[];
  discovering: boolean;
  editingExisting: boolean;
  onChange: (draft: CursorModelDraft) => void;
  onDiscover: () => Promise<boolean>;
}) {
  const modelCombobox = useRef<ComboboxHandle>(null);
  type ModelPatch = Partial<CursorModelDraft["model"]>;
  const setModel = (patch: ModelPatch) => onChange({ ...draft, model: { ...draft.model, ...patch } });
  const numberValue = (value: string) => value === "" ? null : Math.trunc(Number(value));
  const numberText = (value: number | null) => value === null ? "" : String(value);
  const details: ModelDetailsValue = {
    fastModelId: draft.model.fast_model_id,
    displayName: draft.model.display_name,
    tooltip: draft.model.tooltip_data,
    supportsImages: draft.model.supports_images,
    effortOptionsText: draft.effortOptionsText ?? formatOptions(draft.model.effort_options),
    contextOptionsText: draft.contextOptionsText ?? formatOptions(draft.model.context_options),
    defaultEffort: draft.model.default_effort,
    defaultContext: draft.model.default_context,
    maxOutputTokensText: numberText(draft.model.max_completion_tokens),
    customHeadersEnabled: draft.model.custom_headers_enabled,
    customHeadersText: draft.customHeadersText,
    extraParamsEnabled: draft.model.openai_extra_params_enabled,
    extraParamsText: draft.openAIExtraParamsText,
  };
  const patchDetails = (patch: Partial<ModelDetailsValue>) => {
    const model: ModelPatch = {};
    if (patch.fastModelId !== undefined) model.fast_model_id = patch.fastModelId;
    if (patch.displayName !== undefined) model.display_name = patch.displayName;
    if (patch.tooltip !== undefined) model.tooltip_data = patch.tooltip;
    if (patch.supportsImages !== undefined) model.supports_images = patch.supportsImages;
    if (patch.defaultEffort !== undefined) model.default_effort = patch.defaultEffort;
    if (patch.defaultContext !== undefined) model.default_context = patch.defaultContext;
    if (patch.customHeadersEnabled !== undefined) model.custom_headers_enabled = patch.customHeadersEnabled;
    if (patch.maxOutputTokensText !== undefined) model.max_completion_tokens = numberValue(patch.maxOutputTokensText);
    if (patch.extraParamsEnabled !== undefined) model.openai_extra_params_enabled = patch.extraParamsEnabled;
    if (patch.effortOptionsText !== undefined) {
      model.effort_options = parseOptions(patch.effortOptionsText);
    }
    if (patch.contextOptionsText !== undefined) {
      model.context_options = parseOptions(patch.contextOptionsText);
    }
    let next: CursorModelDraft = { ...draft, model: { ...draft.model, ...model } };
    if (patch.effortOptionsText !== undefined) next.effortOptionsText = patch.effortOptionsText;
    if (patch.contextOptionsText !== undefined) next.contextOptionsText = patch.contextOptionsText;
    if (patch.customHeadersText !== undefined) next = applyCustomHeadersText(next, patch.customHeadersText);
    if (patch.extraParamsText !== undefined) next.openAIExtraParamsText = patch.extraParamsText;
    onChange(next);
  };
  const apiKeyValue = draft.apiKey.op === "replace" ? draft.apiKey.value : "";
  const apiKeyPlaceholder = editingExisting && draft.apiKey.op === "preserve" ? "••••••••" : "sk-xxxxxx";
  // 编辑/复制已有模型时 preserve 由服务端从源模型解析；新模型需要显式替换密钥。
  const hasApiKey = draft.apiKey.op === "preserve" ? editingExisting : Boolean(draft.apiKey.value.trim());
  const canDiscover = Boolean(draft.model.base_url.trim() && hasApiKey);
  const discoverModels = async () => {
    if (await onDiscover()) modelCombobox.current?.openAll();
  };
  const requestUrlPlaceholder = draft.model.use_full_url
    ? draft.model.openai_endpoint === "/v1/chat/completions"
      ? "https://api.openai.com/v1/chat/completions"
      : "https://api.openai.com/v1/responses"
    : "https://api.openai.com";

  return <div className={styles.editor}>
    <div className={styles.grid}>
      <FormField label={t("请求协议")} hint={t("只改变请求与响应格式，不改变请求地址。")}> <Select ariaLabel={t("请求协议")} value={draft.model.openai_endpoint} options={[
        { value: "/v1/responses", label: "Responses API" },
        { value: "/v1/chat/completions", label: "Chat Completions API" },
      ]} onChange={(openai_endpoint) => setModel({ openai_endpoint })} /></FormField>

      <div className={styles.urlField}>
        <FormField label={draft.model.use_full_url ? t("完整请求 URL") : t("服务器地址")} hint={draft.model.use_full_url ? t("系统会原样使用此地址，不追加或修改请求路径。") : t("系统会根据请求协议自动追加标准端点路径。")}> <TextInput placeholder={requestUrlPlaceholder} value={draft.model.base_url} onChange={(event) => setModel({ base_url: event.target.value })} /></FormField>
        <Checkbox checked={draft.model.use_full_url} label={t("使用完整请求地址")} onChange={(use_full_url) => setModel({ use_full_url })} />
      </div>
      <FormField label="API Key" hint={editingExisting ? t("占位符表示已保存；输入新值即可替换。") : t("访问模型服务所需的密钥。")}> <SecretTextInput placeholder={apiKeyPlaceholder} autoComplete="off" value={apiKeyValue} onChange={(event) => onChange(applyApiKeyInput(draft, event.target.value, editingExisting))} /></FormField>

      <FormField label={t("模型名称")} hint={t("可直接输入，或从接口读取模型列表。")}><Combobox ref={modelCombobox} value={draft.model.model_id} options={modelOptions} placeholder="gpt-5" append={<Button className={styles.discoverButton} disabled={discovering || !canDiscover} onClick={() => void discoverModels()}>{discovering ? t("获取中…") : t("获取模型")}</Button>} onChange={(model_id) => setModel({ model_id, display_name: draft.model.display_name || model_id })} /></FormField>
      <ModelDetailsFields
        kind="openai"
        value={details}
        tooltipPreview={modelTooltipMarkdown(draft.model.display_name, draft.model.tooltip_data)}
        contextWindowTokens={draft.model.context_window_tokens}
        onChange={patchDetails}
      />
    </div>
  </div>;
}
