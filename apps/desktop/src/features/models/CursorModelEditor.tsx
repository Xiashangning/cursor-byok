import { useRef, useState } from "react";
import type { ModelInput, ModelType } from "../../shared/api";
import { defaultContextOptions, defaultCustomHeadersText, defaultEffortOptions, effectiveCustomHeaders, formatOptions, parseOptions } from "../../shared/utils/modelDefaults";
import { modelPresets, presetEndpoint, trimTrailingSlash, type ModelPreset } from "../../shared/utils/modelPresets";
import { effectiveContextDefault, effectiveEffortDefault } from "./modelAxes";
import { modelTooltipMarkdown } from "./modelTooltip";
import { Button } from "../../shared/ui/Button";
import { Checkbox } from "../../shared/ui/Checkbox";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import { MarkdownInput } from "../../shared/ui/MarkdownInput";
import { Combobox, Select, type ComboboxHandle } from "../../shared/ui/Select";
import { ToggleJsonField } from "./ToggleJsonField";
import { claudeIcon, openAiIcon } from "../../shared/ui/icons";
import { CursorPresetChips } from "./CursorPresetChips";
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
    // 切换协议类型时，若当前地址命中某预设的另一协议端点，自动换到该预设对应协议的端点，
    // 避免出现「类型是 Anthropic、URL 却是 OpenAI chat/completions」的错配
    const other: ModelType = type === "anthropic" ? "openai" : "anthropic";
    const preset = modelPresets.find((candidate) => trimTrailingSlash(presetEndpoint(candidate, other).baseUrl) === trimTrailingSlash(draft.model.base_url.trim()));
    const endpoint = preset ? presetEndpoint(preset, type) : null;
    onChange({
      ...draft,
      providerId: `builtin/${type}`,
      model: {
        ...draft.model,
        type,
        ...(endpoint ? {
          base_url: endpoint.baseUrl,
          use_full_url: endpoint.useFullUrl,
          custom_headers_enabled: endpoint.customHeaders !== null,
          custom_headers: endpoint.customHeaders ? { ...endpoint.customHeaders } : {},
        } : {}),
        openai_endpoint: type === "openai" ? (endpoint?.openaiEndpoint || draft.model.openai_endpoint || "/v1/responses") : "",
      },
      customHeadersText: JSON.stringify(effectiveCustomHeaders(
        type,
        endpoint ? endpoint.customHeaders !== null : draft.model.custom_headers_enabled,
        endpoint ? endpoint.customHeaders ?? {} : draft.model.custom_headers,
      ), null, 2),
    });
  };
  const numberValue = (value: string) => value === "" ? null : Math.trunc(Number(value));
  // 编辑已有模型时密钥在编辑器里是脱敏占位符,发现请求由服务端从存储回填
  const canDiscover = Boolean(draft.model.base_url.trim() && (draft.model.api_key.trim() || editingExisting));
  // 选中预设后，把该服务商已知的模型 id 并入下拉，方便直接选（仍可用「获取模型」发现）
  const presetModelOptions = modelPresets
    .filter((preset) => trimTrailingSlash(presetEndpoint(preset, draft.model.type).baseUrl) === trimTrailingSlash(draft.model.base_url.trim()))
    .flatMap((preset) => preset.models.map((item) => item.model_id));
  const combinedOptions = [...new Set([...modelOptions, ...presetModelOptions])];
  const discoverModels = async () => {
    if (await onDiscover()) modelCombobox.current?.openAll();
  };
  const applyPreset = (preset: ModelPreset) => {
    const endpoint = presetEndpoint(preset, draft.model.type);
    const first = preset.models[0];
    // 上下文窗口不是独立输入：预设窗口写入数值 context_window_tokens，
    // 默认 Context 由窗口按服务端优先级派生，不强制入轴、不改写显式默认。
    const presetContext = first?.context_window_tokens ?? null;
    // 切到别家服务商时清空 API Key（不同家的 Key 不能串用）；同一家内切换协议则保留
    const currentBase = trimTrailingSlash(draft.model.base_url.trim());
    const sameProvider = [preset.endpoints.anthropic, preset.endpoints.openai]
      .some((candidate) => trimTrailingSlash(candidate.baseUrl) === currentBase);
    onChange({
      ...draft,
      model: {
        ...draft.model,
        base_url: endpoint.baseUrl,
        use_full_url: endpoint.useFullUrl,
        openai_endpoint: draft.model.type === "openai" ? endpoint.openaiEndpoint : draft.model.openai_endpoint,
        custom_headers_enabled: endpoint.customHeaders !== null,
        custom_headers: endpoint.customHeaders ? { ...endpoint.customHeaders } : {},
        api_key: sameProvider ? draft.model.api_key : "",
        model_id: first?.model_id ?? draft.model.model_id,
        display_name: first?.display_name ?? draft.model.display_name,
        tooltip_data: !draft.model.tooltip_data.trim() || draft.model.tooltip_data === t("备注") ? preset.name : draft.model.tooltip_data,
        ...(presetContext !== null ? { context_window_tokens: presetContext } : {}),
        ...(draft.model.type === "openai"
          ? { max_completion_tokens: first?.max_output_tokens ?? draft.model.max_completion_tokens }
          : { anthropic_max_tokens: first?.max_output_tokens ?? draft.model.anthropic_max_tokens }),
      },
      customHeadersText: JSON.stringify(effectiveCustomHeaders(
        draft.model.type,
        endpoint.customHeaders !== null,
        endpoint.customHeaders ?? {},
      ), null, 2),
    });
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
  // 与 server `configure` 的 axis_supports_reasoning 对齐:只有轴里存在可启用档位,
  // 留空 budget 才会落到 adaptive thinking;只有 none/off 的轴是显式关闭。
  const reasoningCapable = draft.model.effort_options.some((value) => {
    const normalized = value.trim().toLowerCase();
    return Boolean(normalized) && normalized !== "none" && normalized !== "off";
  });
  const setProvider = (providerId: string) => {
    if (providerId === "builtin/openai") setType("openai");
    if (providerId === "builtin/anthropic") setType("anthropic");
  };

  return <div className={styles.editor}>
    <CursorPresetChips type={draft.model.type} baseUrl={draft.model.base_url} onPick={applyPreset} />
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

      <FormField label={t("模型名称")} hint={t("可直接输入，或从接口读取模型列表。")}><Combobox ref={modelCombobox} value={draft.model.model_id} options={combinedOptions} placeholder="gpt-5" append={<Button className={styles.discoverButton} disabled={discovering || !canDiscover} onClick={() => void discoverModels()}>{discovering ? t("获取中…") : t("获取模型")}</Button>} onChange={(model_id) => setModel({ model_id, display_name: draft.model.display_name || model_id })} /></FormField>
      <FormField label={t("Fast 模型名称")} hint={t("Fast 请求使用该模型标识；留空则拒绝 Fast 请求。")}><TextInput aria-label={t("Fast 模型名称")} placeholder={t("留空表示不支持 Fast")} value={draft.model.fast_model_id} onChange={(event) => setModel({ fast_model_id: event.target.value })} /></FormField>
      <FormField label={t("显示名称")} hint={t("仅用于界面展示，不影响请求的模型名称。")}> <TextInput required placeholder={t("例如：主力模型")} value={draft.model.display_name} onChange={(event) => setModel({ display_name: event.target.value })} /></FormField>
      <MarkdownInput className={styles.fullWidth} label={t("备注")} hint={t("显示在 Cursor 模型说明中，支持 Markdown。")} placeholder={t("请输入模型备注")} value={draft.model.tooltip_data} previewValue={modelTooltipMarkdown(draft.model.display_name, draft.model.tooltip_data)} onChange={(tooltip_data) => setModel({ tooltip_data })} />
      <div className={styles.fullWidth}>
        <Checkbox checked={draft.model.supports_images} label={t("支持图片输入")} onChange={(supports_images) => setModel({ supports_images })} />
      </div>

      <FormField label={t("Effort 选项")} hint={t("用逗号分隔模型可用的 effort 值。")}> <TextInput aria-label={t("Effort 选项")} value={effortText ?? formatOptions(draft.model.effort_options)} onChange={(event) => { setEffortText(event.target.value); setModel({ effort_options: parseOptions(event.target.value) }); }} onBlur={(event) => setEffortText(formatOptions(parseOptions(event.target.value)))} /></FormField>
      <FormField label={t("Context 选项")} hint={t("用逗号分隔模型可用的 context 值，例如 200k, 1m。")}> <TextInput aria-label={t("Context 选项")} value={contextText ?? formatOptions(draft.model.context_options)} onChange={(event) => { setContextText(event.target.value); setModel({ context_options: parseOptions(event.target.value) }); }} onBlur={(event) => setContextText(formatOptions(parseOptions(event.target.value)))} /></FormField>
      <div className={styles.defaultsRow}>
        <FormField label={t("默认 Effort")}> <Select ariaLabel={t("默认 Effort")} value={effectiveEffortDefault(draft.model.effort_options, draft.model.default_effort) ?? ""} disabled={!draft.model.effort_options.length} options={draft.model.effort_options.map((value) => ({ value, label: value }))} onChange={(value) => setModel({ default_effort: value || null })} /></FormField>
        <FormField label={t("默认 Context")}> <Select ariaLabel={t("默认 Context")} value={effectiveContextDefault(draft.model.context_options, draft.model.default_context, draft.model.context_window_tokens) ?? ""} disabled={!draft.model.context_options.length || Boolean(draft.model.context_window_tokens && draft.model.context_window_tokens > 0)} options={draft.model.context_options.map((value) => ({ value, label: value }))} onChange={(value) => setModel({ default_context: value || null })} /></FormField>
        {draft.model.type === "openai" ? <div className={styles.defaultsOutput}>
          <FormField className={styles.fullWidth} label={t("最大输出 Token")}> <TextInput type="number" min={1} step={1} placeholder={t("留空使用上游默认值")} value={draft.model.max_completion_tokens ?? ""} onChange={(event) => setModel({ max_completion_tokens: numberValue(event.target.value) })} /></FormField>
        </div> : <div className={styles.defaultsOutput}>
          <FormField label={t("最大输出 Token")}> <TextInput type="number" min={1} step={1} required placeholder="8192" value={draft.model.anthropic_max_tokens ?? ""} onChange={(event) => setModel({ anthropic_max_tokens: numberValue(event.target.value) })} /></FormField>
          <FormField label={t("思考预算 Token")}> <TextInput type="number" min={1024} step={1} placeholder={reasoningCapable ? t("留空使用 adaptive thinking") : "1024"} value={draft.model.thinking_budget_tokens ?? ""} onChange={(event) => setModel({ thinking_budget_tokens: numberValue(event.target.value) })} /></FormField>
        </div>}
      </div>

      <ToggleJsonField
        label={t("自定义 Headers")}
        enabled={draft.model.custom_headers_enabled}
        text={draft.customHeadersText}
        onEnabledChange={(custom_headers_enabled) => setModel({ custom_headers_enabled })}
        onTextChange={(customHeadersText) => onChange({ ...draft, customHeadersText })}
      />
      {draft.model.type === "openai" ? <ToggleJsonField
        label={t("OpenAI 额外参数")}
        enabled={draft.model.openai_extra_params_enabled}
        text={draft.openAIExtraParamsText}
        onEnabledChange={(openai_extra_params_enabled) => setModel({ openai_extra_params_enabled })}
        onTextChange={(openAIExtraParamsText) => onChange({ ...draft, openAIExtraParamsText })}
      /> : <ToggleJsonField
        label={t("Anthropic 额外参数")}
        enabled={draft.model.anthropic_extra_params_enabled}
        text={draft.anthropicExtraParamsText}
        onEnabledChange={(anthropic_extra_params_enabled) => setModel({ anthropic_extra_params_enabled })}
        onTextChange={(anthropicExtraParamsText) => onChange({ ...draft, anthropicExtraParamsText })}
      />}
    </div>
  </div>;
}

