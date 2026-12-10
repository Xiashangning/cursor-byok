import type { ModelType } from "../../shared/api";
import { Checkbox } from "../../shared/ui/Checkbox";
import { FormField, TextInput } from "../../shared/ui/FormControls";
import { MarkdownInput } from "../../shared/ui/MarkdownInput";
import { Select } from "../../shared/ui/Select";
import { formatOptions, parseOptions } from "../../shared/utils/modelDefaults";
import { effectiveContextDefault, effectiveEffortDefault } from "./modelAxes";
import { ToggleJsonField } from "./ToggleJsonField";
import styles from "./CursorSettings.module.scss";

/** "plugin" shares every detail field but has no built-in connection data. */
export type ModelDetailsKind = ModelType | "plugin";

/** Editor state shared by the built-in and plugin model forms. */
export type ModelDetailsValue = {
  fastModelId: string;
  displayName: string;
  tooltip: string;
  supportsImages: boolean;
  effortOptionsText: string;
  contextOptionsText: string;
  defaultEffort: string | null;
  defaultContext: string | null;
  maxOutputTokensText: string;
  thinkingBudgetText?: string;
  customHeadersEnabled: boolean;
  customHeadersText: string;
  extraParamsEnabled: boolean;
  extraParamsText: string;
};

/**
 * Detail fields shared by both model editors: Fast → extra parameters.
 * `kind` only adjusts labels, hints, and the output-token layout; field order
 * stays identical so the built-in and plugin dialogs read the same.
 */
export function ModelDetailsFields({ kind, value, tooltipPreview, contextWindowTokens, disabled, onChange }: {
  kind: ModelDetailsKind;
  value: ModelDetailsValue;
  tooltipPreview: string;
  contextWindowTokens?: number | null;
  disabled?: boolean;
  onChange: (patch: Partial<ModelDetailsValue>) => void;
}) {
  const plugin = kind === "plugin";
  const anthropic = kind === "anthropic";
  const effortOptions = parseOptions(value.effortOptionsText);
  const contextOptions = parseOptions(value.contextOptionsText);
  // 与 server 的轴归一一致：默认值始终显示轴上有效档位，空轴不显示。
  const defaultEffort = effectiveEffortDefault(effortOptions, value.defaultEffort) ?? "";
  const defaultContext = effectiveContextDefault(contextOptions, value.defaultContext, contextWindowTokens ?? null) ?? "";
  // 与 server `configure` 的 axis_supports_reasoning 对齐:只有轴里存在可启用档位,
  // 留空 budget 才会落到 adaptive thinking;只有 none/off 的轴是显式关闭。
  const reasoningCapable = effortOptions.some((option) => {
    const normalized = option.trim().toLowerCase();
    return Boolean(normalized) && normalized !== "none" && normalized !== "off";
  });

  return <>
    <FormField label={t("Fast 模型名称")} hint={plugin ? t("Fast 请求使用该模型标识；留空交给插件处理。") : t("Fast 请求使用该模型标识；留空则拒绝 Fast 请求。")}>
      <TextInput aria-label={t("Fast 模型名称")} placeholder={t("留空表示不支持 Fast")} value={value.fastModelId} disabled={disabled} onChange={(event) => onChange({ fastModelId: event.target.value })} />
    </FormField>
    <FormField label={t("显示名称")} hint={t("仅用于界面展示，不影响请求的模型名称。")}>
      <TextInput required placeholder={t("例如：主力模型")} value={value.displayName} disabled={disabled} onChange={(event) => onChange({ displayName: event.target.value })} />
    </FormField>
    <MarkdownInput className={styles.fullWidth} label={t("备注")} hint={t("显示在 Cursor 模型说明中，支持 Markdown。")} placeholder={t("请输入模型备注")} value={value.tooltip} previewValue={tooltipPreview} disabled={disabled} onChange={(tooltip) => onChange({ tooltip })} />
    <div className={styles.fullWidth}>
      <Checkbox checked={value.supportsImages} label={t("支持图片输入")} disabled={disabled} onChange={(supportsImages) => onChange({ supportsImages })} />
    </div>

    <FormField label={t("Effort 选项")} hint={t("用逗号分隔模型可用的 effort 值。")}>
      <TextInput aria-label={t("Effort 选项")} value={value.effortOptionsText} disabled={disabled} onChange={(event) => onChange({ effortOptionsText: event.target.value })} onBlur={(event) => onChange({ effortOptionsText: formatOptions(parseOptions(event.target.value)) })} />
    </FormField>
    <FormField label={t("Context 选项")} hint={t("用逗号分隔模型可用的 context 值，例如 200k, 1m。")}>
      <TextInput aria-label={t("Context 选项")} value={value.contextOptionsText} disabled={disabled} onChange={(event) => onChange({ contextOptionsText: event.target.value })} onBlur={(event) => onChange({ contextOptionsText: formatOptions(parseOptions(event.target.value)) })} />
    </FormField>
    <div className={styles.defaultsRow}>
      <FormField label={t("默认 Effort")}>
        <Select ariaLabel={t("默认 Effort")} value={defaultEffort} disabled={disabled || !effortOptions.length} options={effortOptions.map((option) => ({ value: option, label: option }))} onChange={(next) => onChange({ defaultEffort: next || null })} />
      </FormField>
      <FormField label={t("默认 Context")}>
        <Select ariaLabel={t("默认 Context")} value={defaultContext} disabled={disabled || !contextOptions.length || Boolean(contextWindowTokens && contextWindowTokens > 0)} options={contextOptions.map((option) => ({ value: option, label: option }))} onChange={(next) => onChange({ defaultContext: next || null })} />
      </FormField>
      {anthropic ? <div className={styles.defaultsOutput}>
        <FormField label={t("最大输出 Token")}>
          <TextInput type="number" min={1} step={1} required placeholder="8192" value={value.maxOutputTokensText} disabled={disabled} onChange={(event) => onChange({ maxOutputTokensText: event.target.value })} />
        </FormField>
        <FormField label={t("思考预算 Token")}>
          <TextInput type="number" min={1024} step={1} placeholder={reasoningCapable ? t("留空使用 adaptive thinking") : "1024"} value={value.thinkingBudgetText ?? ""} disabled={disabled} onChange={(event) => onChange({ thinkingBudgetText: event.target.value })} />
        </FormField>
      </div> : plugin ? <FormField label={t("最大输出 Token")}>
        <TextInput type="number" min={1} step={1} placeholder={t("留空使用上游默认值")} value={value.maxOutputTokensText} disabled={disabled} onChange={(event) => onChange({ maxOutputTokensText: event.target.value })} />
      </FormField> : <div className={styles.defaultsOutput}>
        <FormField className={styles.fullWidth} label={t("最大输出 Token")}>
          <TextInput type="number" min={1} step={1} placeholder={t("留空使用上游默认值")} value={value.maxOutputTokensText} disabled={disabled} onChange={(event) => onChange({ maxOutputTokensText: event.target.value })} />
        </FormField>
      </div>}
    </div>

    <ToggleJsonField
      label={t("自定义 Headers")}
      enabled={value.customHeadersEnabled}
      text={value.customHeadersText}
      disabled={disabled}
      onEnabledChange={(customHeadersEnabled) => onChange({ customHeadersEnabled })}
      onTextChange={(customHeadersText) => onChange({ customHeadersText })}
    />
    <ToggleJsonField
      label={anthropic ? t("Anthropic 额外参数") : plugin ? t("额外参数") : t("OpenAI 额外参数")}
      enabled={value.extraParamsEnabled}
      text={value.extraParamsText}
      disabled={disabled}
      onEnabledChange={(extraParamsEnabled) => onChange({ extraParamsEnabled })}
      onTextChange={(extraParamsText) => onChange({ extraParamsText })}
    />
  </>;
}