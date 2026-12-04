import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useEffectOnCreate } from "keepalive-for-react";
import {
  api,
  pluginText,
  type CommitMode,
  type CommitSettings,
  type CommitSettingsView,
  type Model,
  type PluginDescriptor,
  type SelectionParameters,
  getDisabledPluginModelIds,
} from "../../shared/api";
import { useI18n } from "../../i18n/store";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { Button } from "../../shared/ui/Button";
import { Modal } from "../../shared/ui/Modal";
import { ModelSelect, type ModelSelectOption } from "../../shared/ui/ModelSelect";
import { Select } from "../../shared/ui/Select";
import { claudeIcon, flatColorOrganizationIcon, openAiIcon } from "../../shared/ui/icons";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import controls from "../../shared/ui/Controls.module.scss";
import { modelProviderName } from "../../shared/utils/modelProvider";
import styles from "./CommitSettingsCard.module.scss";

type RequestKind = "load" | "model" | "prompt";
type SettingsRequest = { modelId: string | null; builtIn: boolean };


/** A built-in model executes only when it has an upstream model name and a
 *  usable endpoint; the server rejects drafts and incomplete models. */
export function isCustomCommitModel(model: Model) {
  return model.model_id.trim() !== ""
    && model.base_url.trim() !== ""
    && model.api_key.trim() !== "";
}

/** Configured built-in models plus enabled plugin models from configured
 *  providers, minus the live disabled set. */
export function customCommitModelOptions(
  models: Model[],
  plugins: PluginDescriptor[],
  locale: string,
  disabledPluginModels: ReadonlySet<string> = new Set(),
): ModelSelectOption[] {
  return [
    ...models.filter(isCustomCommitModel).map((model) => ({
      value: model.model_hash,
      label: model.display_name && model.display_name !== model.model_id
        ? `${model.display_name}（${model.model_id}）`
        : model.display_name || model.model_id,
      group: modelProviderName(model),
      icon: model.type === "anthropic" ? claudeIcon : openAiIcon,
    })),
    ...plugins.flatMap((plugin) => plugin.providers.flatMap((provider) =>
      provider.configured
        ? provider.models
            .filter((model) => model.enabled && !disabledPluginModels.has(model.id))
            .map((model) => ({
              value: model.id,
              label: model.displayName,
              group: pluginText(provider.displayName, locale) || model.pluginName,
              iconSrc: model.icon || undefined,
              icon: model.icon ? undefined : flatColorOrganizationIcon,
            }))
        : [])),
  ];
}

/** The mode is the only destination selector. Direct never carries a model
 *  selection, so a stale draft cannot become an implicit destination. */
export function commitSettingsPayload(
  mode: CommitMode,
  modelId: string,
  parameters: SelectionParameters,
  prompt: string,
  defaultPrompt: string,
  locale: CommitSettings["prompt_locale"],
): CommitSettings {
  const trimmed = prompt.trim();
  const custom = mode === "custom";
  return {
    mode,
    model_id: custom ? modelId : "",
    parameters: custom ? parameters : {},
    prompt: trimmed === defaultPrompt.trim() ? "" : trimmed,
    prompt_locale: locale,
  };
}

function commitModeLabel(mode: CommitMode) {
  return mode === "custom" ? t("自定义") : t("直连");
}

function commitModeDescription(mode: CommitMode) {
  return mode === "direct" ? t("请求转发到 Cursor 上游，不经过 TAB 或第三方服务。") : undefined;
}

export function CommitSettingsCard() {
  const { models, plugins } = useAppStore();
  const { locale } = useI18n();
  const message = useMessage();
  const [view, setView] = useState<CommitSettingsView | null>(null);
  const [modeDraft, setModeDraft] = useState<CommitMode>("direct");
  const [modelDraft, setModelDraft] = useState("");
  const [editing, setEditing] = useState(false);
  const [savingModel, setSavingModel] = useState(false);
  const [promptOpen, setPromptOpen] = useState(false);
  const [promptDraft, setPromptDraft] = useState("");
  const [savingPrompt, setSavingPrompt] = useState(false);
  const previousModels = useRef(models);
  const [modelDeletionVersion, setModelDeletionVersion] = useState(0);
  // Model toggles update the shared cache before any plugin refetch; follow that
  // event so the destination list cannot offer a model the user just disabled.
  const [disabledPluginModels, setDisabledPluginModels] = useState<Set<string>>(
    () => getDisabledPluginModelIds(),
  );
  useEffect(() => {
    const handleUpdate = () => setDisabledPluginModels(getDisabledPluginModelIds());
    // Activity reveal re-runs this effect but loses events dispatched while hidden,
    // so re-read the live cache before subscribing.
    handleUpdate();
    window.addEventListener("cursor_plugin_models_changed", handleUpdate);
    return () => window.removeEventListener("cursor_plugin_models_changed", handleUpdate);
  }, []);
  // Ownership is per request, not per locale load or Activity activation.
  const requests = useRef<Partial<Record<RequestKind, SettingsRequest>> & { destroyed?: boolean }>({});
  const ownsRequest = useCallback((kind: RequestKind, request: SettingsRequest) =>
    requests.current[kind] === request && (!request.builtIn ||
      appStore.getSnapshot().models.some((model) => model.model_hash === request.modelId)), []);
  const beginRequest = useCallback((kind: RequestKind, modelId: string | null) => {
    const request = { modelId, builtIn: models.some((model) => model.model_hash === modelId) };
    if (!requests.current.destroyed) requests.current[kind] = request;
    return request;
  }, [models]);

  // Activity hides/re-activates effects; only destroying the cached page ends
  // its pending saves. The existing keep-alive library owns that distinction.
  useEffectOnCreate(() => () => { requests.current = { destroyed: true }; });

  useEffect(() => {
    const current = new Set(models.map((model) => model.model_hash));
    const removed = new Set(previousModels.current
      .filter((model) => !current.has(model.model_hash)).map((model) => model.model_hash));
    previousModels.current = models;
    if (!removed.size) return;
    for (const kind of ["load", "model", "prompt"] as const) {
      const request = requests.current[kind];
      if (request?.modelId && removed.has(request.modelId)) {
        delete requests.current[kind];
        if (kind === "model") setSavingModel(false);
        if (kind === "prompt") setSavingPrompt(false);
      }
    }
    const selectedRemoved = !!view && removed.has(view.model_id);
    if (selectedRemoved) {
      setView(null);
      setPromptOpen(false);
      setPromptDraft("");
    }
    if (editing && removed.has(modelDraft)) {
      // The server resets a deleted selection to direct; leave the editor so the
      // reloaded destination is visible instead of a stale draft.
      setModelDraft("");
      setModeDraft("direct");
      setEditing(false);
    }
    // An unresolved first GET has no known selection yet; restart it after a
    // deletion. A loaded, unrelated selection needs no reload or editor reset.
    if (selectedRemoved || !view) setModelDeletionVersion((version) => version + 1);
  }, [models, view, editing, modelDraft]);

  useEffect(() => {
    // A read started during a save could arrive after it with a pre-save view.
    // Locale/activation may restart reads, but never take ownership of PUTs.
    if (requests.current.model || requests.current.prompt || requests.current.destroyed) return;
    const request = beginRequest("load", null);
    void (async () => {
      try {
        let loaded = await api.commitSettings(locale);
        request.modelId = loaded.model_id;
        request.builtIn = models.some((model) => model.model_hash === loaded.model_id);
        if (!ownsRequest("load", request)) return;
        // A stored selection that no longer resolves stays visible as invalid;
        // rewriting it (even for a locale change) would be rejected by the server.
        const live = appStore.getSnapshot();
        const destinationUsable = loaded.mode === "direct"
          || customCommitModelOptions(live.models, live.plugins, locale, getDisabledPluginModelIds())
            .some((option) => option.value === loaded.model_id);
        if (!loaded.prompt.trim() && loaded.prompt_locale !== locale && destinationUsable) {
          loaded = await api.setCommitSettings({
            mode: loaded.mode,
            model_id: loaded.model_id,
            parameters: loaded.parameters,
            prompt: "",
            prompt_locale: locale,
          });
        }
        if (ownsRequest("load", request)) setView(loaded);
      } catch (cause) {
        if (ownsRequest("load", request)) message(errorText(cause));
      } finally {
        if (requests.current.load === request) delete requests.current.load;
      }
    })();
    return () => {
      if (requests.current.load === request) delete requests.current.load;
    };
    // Model list changes are handled by the deletion effect above, not refresh
    // reference changes; drafts are never initialized by an asynchronous read.
  }, [locale, message, modelDeletionVersion, savingModel, savingPrompt]);

  const modelOptions = useMemo(
    () => customCommitModelOptions(models, plugins, locale, disabledPluginModels),
    [models, plugins, locale, disabledPluginModels],
  );

  const persist = useCallback(
    async (mode: CommitMode, modelId: string, prompt: string) => {
      if (!view) return null;
      return api.setCommitSettings(commitSettingsPayload(
        mode,
        modelId,
        modelId === view.model_id ? view.parameters : {},
        prompt,
        view.default_prompt,
        locale,
      ));
    },
    [view, locale],
  );

  const editDestination = useCallback(() => {
    if (!view) return;
    setModeDraft(view.mode);
    setModelDraft(view.model_id);
    setEditing(true);
  }, [view]);

  const cancelDestinationEdit = useCallback(() => {
    setModeDraft(view?.mode ?? "direct");
    setModelDraft(view?.model_id ?? "");
    setEditing(false);
  }, [view]);

  const saveDestination = useCallback(async () => {
    if (!view || savingModel || requests.current.model) return;
    if (modeDraft === "custom" && !modelOptions.some((option) => option.value === modelDraft)) return;
    const request = beginRequest("model", modelDraft);
    if (!ownsRequest("model", request)) { delete requests.current.model; return; }
    delete requests.current.load;
    setSavingModel(true);
    try {
      const saved = await persist(modeDraft, modelDraft, view.prompt);
      if (!ownsRequest("model", request)) return;
      if (saved) {
        setView(saved);
        setModelDraft(saved.model_id);
        setEditing(false);
      }
    } catch (cause) {
      if (ownsRequest("model", request)) message(errorText(cause));
    } finally {
      if (requests.current.model === request) {
        delete requests.current.model;
        setSavingModel(false);
      }
    }
  }, [modeDraft, modelDraft, view, savingModel, modelOptions, persist, message, beginRequest, ownsRequest]);

  const openPrompt = useCallback(() => {
    if (!view) return;
    setPromptDraft(view.prompt || view.default_prompt);
    setPromptOpen(true);
  }, [view]);

  const savePrompt = useCallback(async () => {
    if (!view || savingPrompt || requests.current.prompt) return;
    const request = beginRequest("prompt", view.model_id);
    if (!ownsRequest("prompt", request)) { delete requests.current.prompt; return; }
    delete requests.current.load;
    setSavingPrompt(true);
    try {
      const saved = await persist(view.mode, view.model_id, promptDraft);
      if (!ownsRequest("prompt", request)) return;
      if (saved) setView(saved);
      setPromptOpen(false);
      message(t("提示词设置已保存"));
    } catch (cause) {
      if (ownsRequest("prompt", request)) message(errorText(cause));
    } finally {
      if (requests.current.prompt === request) {
        delete requests.current.prompt;
        setSavingPrompt(false);
      }
    }
  }, [view, savingPrompt, promptDraft, persist, message, beginRequest, ownsRequest]);

  const resetPrompt = useCallback(() => {
    if (!view) return;
    setPromptDraft(view.default_prompt);
  }, [view]);

  const selectedModel = modelOptions.find((option) => option.value === view?.model_id);
  // An id that no longer resolves is shown as invalid instead of falling back
  // to another destination or another model.
  const selectedModelLabel = !view
    ? t("加载中…")
    : selectedModel?.label
      ?? (view.model_id ? `${view.model_id}（${t("已失效")}）` : t("未配置"));
  const customWithoutModel = modeDraft === "custom"
    && !modelOptions.some((option) => option.value === modelDraft);
  const modeDescription = editing
    ? commitModeDescription(modeDraft)
    : view ? commitModeDescription(view.mode) : undefined;
  const action = editing ? (
    <div className={controls.actionGroup}>
      <Button size="small" disabled={savingModel} onClick={cancelDestinationEdit}>{t("取消")}</Button>
      <Button variant="primary" size="small" disabled={savingModel || customWithoutModel} onClick={() => void saveDestination()}>
        {savingModel ? t("保存中…") : t("保存")}
      </Button>
    </div>
  ) : (
    <div className={controls.actionGroup}>
      <button type="button" className={controls.textButton} disabled={!view} onClick={openPrompt}>
        {t("提示词设置")}
      </button>
      <button type="button" className={controls.textButton} disabled={!view} onClick={editDestination}>
        {t("编辑")}
      </button>
    </div>
  );

  return (
    <>
      <TitledCard title="Commit" action={action}>
        <div className={styles.content}>
          <div className={styles.row}>
            <div className={styles.details}>
              <strong>{t("调用方式")}</strong>
              {modeDescription && <small>{modeDescription}</small>}
            </div>
            {editing ? <div className={styles.select}>
              <Select
                value={modeDraft}
                ariaLabel={t("调用方式")}
                disabled={savingModel}
                options={[
                  { value: "direct", label: t("直连") },
                  { value: "custom", label: t("自定义") },
                ]}
                onChange={(mode) => setModeDraft(mode as CommitMode)}
              />
            </div> : <span className={styles.value}>{view ? commitModeLabel(view.mode) : t("加载中…")}</span>}
          </div>
          {!editing && view?.mode === "custom" && <div className={styles.row}>
            <div className={styles.details}>
              <strong>{t("生成模型")}</strong>
              {!selectedModel && <small>{t("所选模型已不可用，请重新选择。")}</small>}
            </div>
            <span className={styles.value}>{selectedModelLabel}</span>
          </div>}
          {editing && modeDraft === "custom" && <div className={styles.row}>
            <div className={styles.details}>
              <strong>{t("生成模型")}</strong>
              <small>{customWithoutModel && modelDraft
                ? t("所选模型已不可用，请重新选择。")
                : t("只列出已配置且已启用的内置与插件模型。")}</small>
            </div>
            <div className={styles.select}>
              <ModelSelect
                mode="single"
                value={modelDraft}
                options={modelOptions}
                disabled={savingModel}
                label={t("生成模型")}
                onChange={setModelDraft}
              />
            </div>
          </div>}
        </div>
      </TitledCard>

      <Modal
        open={promptOpen}
        title={t("提示词设置")}
        wide
        fullHeight
        busy={savingPrompt}
        onClose={() => setPromptOpen(false)}
        onSubmit={() => void savePrompt()}
        submitLabel={t("保存")}
        closeLabel={t("取消")}
        secondaryAction={
          <button type="button" className={controls.secondary} onClick={resetPrompt}>
            {t("恢复默认")}
          </button>
        }
      >
        <textarea
          className={styles.promptEditor}
          value={promptDraft}
          spellCheck={false}
          aria-label={t("提交信息提示词")}
          onChange={(event) => setPromptDraft(event.target.value)}
        />
      </Modal>
    </>
  );
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}
