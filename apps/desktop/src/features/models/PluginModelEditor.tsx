import { forwardRef, useImperativeHandle, useState } from "react";
import type { PluginModelDescriptor, PluginModelOverrideInput } from "../../shared/api";
import { Checkbox } from "../../shared/ui/Checkbox";
import { FormField, TextInput } from "../../shared/ui/FormControls";
import { MarkdownInput } from "../../shared/ui/MarkdownInput";
import { Select } from "../../shared/ui/Select";
import { axisDefault, formatOptions, mergeHeaders, parseOptions } from "../../shared/utils/modelDefaults";
import { parseHeaders, parseObject } from "./modelDraft";
import { pluginTooltipMarkdown } from "./modelTooltip";
import { ToggleJsonField } from "./ToggleJsonField";
import styles from "./CursorSettings.module.scss";

export type PluginModelEditorHandle = { save: () => void };

type PluginModelEditorProps = {
  model: PluginModelDescriptor;
  busy: boolean;
  onSave: (input: PluginModelOverrideInput) => void;
};

export const PluginModelEditor = forwardRef<PluginModelEditorHandle, PluginModelEditorProps>(function PluginModelEditor({ model, busy, onSave }, ref) {
  const [displayName, setDisplayName] = useState(model.displayName);
  const [tooltip, setTooltip] = useState(model.description ?? "");
  const [effortText, setEffortText] = useState(() => formatOptions(model.effortOptions));
  const [contextText, setContextText] = useState(() => formatOptions(model.contextOptions));
  const [defaultEffort, setDefaultEffort] = useState(model.defaultEffort ?? "");
  const [defaultContext, setDefaultContext] = useState(model.defaultContext ?? "");
  const [maxTokensText, setMaxTokensText] = useState(model.maxOutputTokens === null ? "" : String(model.maxOutputTokens));
  const [fastModelId, setFastModelId] = useState(model.fastModelId ?? "");
  const [supportsImages, setSupportsImages] = useState(model.images);
  const [customHeadersEnabled, setCustomHeadersEnabled] = useState(model.customHeadersEnabled);
  const [customHeadersText, setCustomHeadersText] = useState(() => JSON.stringify(
    mergeHeaders(model.defaultHeaders, model.customHeadersEnabled ? model.customHeaders : {}),
    null,
    2,
  ));
  const [extraParamsEnabled, setExtraParamsEnabled] = useState(model.extraParamsEnabled);
  const [extraParamsText, setExtraParamsText] = useState(() => JSON.stringify(model.extraParams, null, 2));
  useImperativeHandle(ref, () => ({
    save: () => {
      const name = displayName.trim();
      if (!name) throw new Error(t("显示名称不能为空"));
      onSave({
        id: model.id,
        displayName: name,
        tooltip: tooltip.trim(),
        effortOptions: parseOptions(effortText),
        contextOptions: parseOptions(contextText),
        maxOutputTokens: maxTokensText === "" ? null : Math.trunc(Number(maxTokensText)),
        defaultEffort: defaultEffort || null,
        defaultContext: defaultContext || null,
        fastModelId: fastModelId.trim(),
        supportsImages,
        customHeadersEnabled,
        customHeaders: parseHeaders(customHeadersText),
        extraParamsEnabled,
        extraParams: parseObject(extraParamsText, t("额外参数")),
      });
    },
  }));
  return <div className={styles.editor}>
    <div className={styles.grid}>
      <FormField label={t("模型名称")}><div className={styles.staticValue}>{model.modelId}</div></FormField>
      <FormField label={t("显示名称")} hint={t("仅用于界面展示，不影响请求的模型名称。")}>
        <TextInput required value={displayName} disabled={busy} onChange={(event) => setDisplayName(event.target.value)} />
      </FormField>
      <FormField label={t("Fast 模型名称")} hint={t("Fast 请求使用该模型标识；留空交给插件处理。")}>
        <TextInput aria-label={t("Fast 模型名称")} placeholder={t("留空表示不支持 Fast")} value={fastModelId} disabled={busy} onChange={(event) => setFastModelId(event.target.value)} />
      </FormField>
      <div className={styles.fullWidth}>
        <Checkbox checked={supportsImages} label={t("支持图片输入")} disabled={busy} onChange={setSupportsImages} />
      </div>
      <MarkdownInput
        className={styles.fullWidth}
        label={t("备注")}
        hint={t("显示在 Cursor 模型说明中，支持 Markdown。")}
        value={tooltip}
        previewValue={pluginTooltipMarkdown(displayName, tooltip, model.quotaSummary, model.modelNote)}
        disabled={busy}
        onChange={setTooltip}
      />
      <FormField label={t("Effort 选项")} hint={t("用逗号分隔模型可用的 effort 值。")}>
        <TextInput aria-label={t("Effort 选项")} value={effortText} disabled={busy} onChange={(event) => { setEffortText(event.target.value); setDefaultEffort(axisDefault(parseOptions(event.target.value), defaultEffort)); }} onBlur={(event) => setEffortText(formatOptions(parseOptions(event.target.value)))} />
      </FormField>
      <FormField label={t("Context 选项")} hint={t("用逗号分隔模型可用的 context 值，例如 200k, 1m。")}>
        <TextInput aria-label={t("Context 选项")} value={contextText} disabled={busy} onChange={(event) => { setContextText(event.target.value); setDefaultContext(axisDefault(parseOptions(event.target.value), defaultContext)); }} onBlur={(event) => setContextText(formatOptions(parseOptions(event.target.value)))} />
      </FormField>
      <div className={styles.defaultsRow}>
        <FormField label={t("默认 Effort")}>
          <Select ariaLabel={t("默认 Effort")} value={axisDefault(parseOptions(effortText), defaultEffort)} disabled={busy} options={parseOptions(effortText).map((value) => ({ value, label: value }))} onChange={setDefaultEffort} />
        </FormField>
        <FormField label={t("默认 Context")}>
          <Select ariaLabel={t("默认 Context")} value={axisDefault(parseOptions(contextText), defaultContext)} disabled={busy} options={parseOptions(contextText).map((value) => ({ value, label: value }))} onChange={setDefaultContext} />
        </FormField>
        <FormField label={t("最大输出 Token")}>
          <TextInput type="number" min={1} step={1} placeholder={t("留空使用上游默认值")} value={maxTokensText} disabled={busy} onChange={(event) => setMaxTokensText(event.target.value)} />
        </FormField>
      </div>
      <ToggleJsonField label={t("自定义 Headers")} enabled={customHeadersEnabled} text={customHeadersText} disabled={busy} onEnabledChange={setCustomHeadersEnabled} onTextChange={setCustomHeadersText} />
      <ToggleJsonField label={t("额外参数")} enabled={extraParamsEnabled} text={extraParamsText} disabled={busy} onEnabledChange={setExtraParamsEnabled} onTextChange={setExtraParamsText} />
    </div>
  </div>;
});
