import { forwardRef, useImperativeHandle, useState } from "react";
import type { PluginModelDescriptor, PluginModelOverrideInput } from "../../shared/api";
import { FormField } from "../../shared/ui/FormControls";
import { formatOptions, parseOptions } from "../../shared/utils/modelDefaults";
import { ModelDetailsFields, type ModelDetailsValue } from "./ModelDetailsFields";
import { applyHeaderStateText, headerStateFromValues, headerTargetsFromText, parseObject } from "./modelDraft";
import { pluginTooltipMarkdown } from "./modelTooltip";
import styles from "./CursorSettings.module.scss";

export type PluginModelEditorHandle = { save: () => void };

type PluginModelEditorProps = {
  model: PluginModelDescriptor;
  busy: boolean;
  onSave: (input: PluginModelOverrideInput) => void;
};

export const PluginModelEditor = forwardRef<PluginModelEditorHandle, PluginModelEditorProps>(function PluginModelEditor({ model, busy, onSave }, ref) {
  const [details, setDetails] = useState<ModelDetailsValue>(() => ({
    fastModelId: model.fastModelId ?? "",
    displayName: model.displayName,
    tooltip: model.description ?? "",
    supportsImages: model.images,
    effortOptionsText: formatOptions(model.effortOptions),
    contextOptionsText: formatOptions(model.contextOptions),
    defaultEffort: model.defaultEffort,
    defaultContext: model.defaultContext,
    maxOutputTokensText: model.maxOutputTokens === null ? "" : String(model.maxOutputTokens),
    customHeadersEnabled: model.customHeadersEnabled,
    customHeadersText: JSON.stringify(model.customHeaders, null, 2),
    defaultHeadersText: JSON.stringify(model.defaultHeaders, null, 2),
    extraParamsEnabled: model.extraParamsEnabled,
    extraParamsText: JSON.stringify(model.extraParams, null, 2),
  }));
  const [headerState, setHeaderState] = useState(() => headerStateFromValues(model.customHeaders, "preserve"));
  useImperativeHandle(ref, () => ({
    save: () => {
      const name = details.displayName.trim();
      if (!name) throw new Error(t("显示名称不能为空"));
      onSave({
        id: model.id,
        displayName: name,
        tooltip: details.tooltip.trim(),
        effortOptions: parseOptions(details.effortOptionsText),
        contextOptions: parseOptions(details.contextOptionsText),
        maxOutputTokens: details.maxOutputTokensText === "" ? null : Math.trunc(Number(details.maxOutputTokensText)),
        defaultEffort: details.defaultEffort || null,
        defaultContext: details.defaultContext || null,
        fastModelId: details.fastModelId.trim(),
        supportsImages: details.supportsImages,
        customHeadersEnabled: details.customHeadersEnabled,
        customHeaders: headerTargetsFromText(details.customHeadersText, headerState),
        extraParamsEnabled: details.extraParamsEnabled,
        extraParams: parseObject(details.extraParamsText, t("额外参数")),
      });
    },
  }));
  const patchDetails = (patch: Partial<ModelDetailsValue>) => {
    const { customHeadersText } = patch;
    if (customHeadersText !== undefined) {
      setHeaderState((current) => applyHeaderStateText(current, customHeadersText));
    }
    setDetails((current) => ({ ...current, ...patch }));
  };
  return <div className={styles.editor}>
    <div className={styles.grid}>
      <FormField label={t("模型名称")}><div className={styles.staticValue}>{model.modelId}</div></FormField>
      <ModelDetailsFields
        kind="plugin"
        value={details}
        tooltipPreview={pluginTooltipMarkdown(details.displayName, details.tooltip, model.quotaSummary, model.modelNote)}
        disabled={busy}
        onChange={patchDetails}
      />
    </div>
  </div>;
});
