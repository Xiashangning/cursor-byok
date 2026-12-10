import { forwardRef, useImperativeHandle, useState } from "react";
import type { PluginModelDescriptor, PluginModelOverrideInput } from "../../shared/api";
import { FormField } from "../../shared/ui/FormControls";
import { formatOptions, mergeHeaders, parseOptions } from "../../shared/utils/modelDefaults";
import { effectiveContextDefault, effectiveEffortDefault } from "./modelAxes";
import { ModelDetailsFields, type ModelDetailsValue } from "./ModelDetailsFields";
import { parseHeaders, parseObject } from "./modelDraft";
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
    customHeadersText: JSON.stringify(
      mergeHeaders(model.defaultHeaders, model.customHeadersEnabled ? model.customHeaders : {}),
      null,
      2,
    ),
    extraParamsEnabled: model.extraParamsEnabled,
    extraParamsText: JSON.stringify(model.extraParams, null, 2),
  }));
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
        customHeaders: parseHeaders(details.customHeadersText),
        extraParamsEnabled: details.extraParamsEnabled,
        extraParams: parseObject(details.extraParamsText, t("额外参数")),
      });
    },
  }));
  return <div className={styles.editor}>
    <div className={styles.grid}>
      <FormField label={t("模型名称")}><div className={styles.staticValue}>{model.modelId}</div></FormField>
      <ModelDetailsFields
        kind="plugin"
        value={details}
        tooltipPreview={pluginTooltipMarkdown(details.displayName, details.tooltip, model.quotaSummary, model.modelNote)}
        disabled={busy}
        onChange={(patch) => setDetails((current) => {
          const next = { ...current, ...patch };
          // 轴编辑后默认值归一，与服务端契约保持一致。
          if (patch.effortOptionsText !== undefined) next.defaultEffort = effectiveEffortDefault(parseOptions(patch.effortOptionsText), next.defaultEffort);
          if (patch.contextOptionsText !== undefined) next.defaultContext = effectiveContextDefault(parseOptions(patch.contextOptionsText), next.defaultContext, null);
          return next;
        })}
      />
    </div>
  </div>;
});