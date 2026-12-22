import { useCallback, useEffect, useRef, useState } from "react";
import { api, configuredPluginModels, type Model, type PluginModelDescriptor, type PluginModelOverrideInput } from "../../shared/api";
import { CursorCaGate, CursorCaProvider, CursorModelGate, CursorModelProvider } from "./CursorGates";
import { CursorModelCards, cursorModelGroups, type CursorModelGroup } from "./CursorModelCards";
import { CursorModelEditor } from "./CursorModelEditor";
import { PluginModelEditor, type PluginModelEditorHandle } from "./PluginModelEditor";
import { CursorModelTestResult, type CursorModelTestState } from "./CursorModelTestResult";
import { CursorSettingsPanel } from "./CursorSettingsPanel";
import styles from "./CursorSettings.module.scss";
import { PageContent } from "../../shell/layout/PageContent";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { Modal } from "../../shared/ui/Modal";
import { Switch } from "../../shared/ui/Switch";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { addIcon, gearIcon } from "../../shared/ui/icons";
import { useMessage } from "../../shared/ui/message";
import { PageActions } from "../../shell/PageActions";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { draftFromDefaults, draftFromModel, draftInput, discoveryInput, duplicateDraft, targetFromModel, type CursorModelDraft } from "./modelDraft";

export function CursorSettingsPage() {
  const { models, cursorHarness, cursorBusy, plugins } = useAppStore();
  const message = useMessage();
  const [draft, setDraft] = useState<CursorModelDraft | null>(null);
  const [editing, setEditing] = useState<Model | null>(null);
  const [duplicateSource, setDuplicateSource] = useState<Model | null>(null);
  const [pluginEditing, setPluginEditing] = useState<PluginModelDescriptor | null>(null);
  const [pluginSaving, setPluginSaving] = useState(false);
  const pluginEditorRef = useRef<PluginModelEditorHandle>(null);
  const [modelOptions, setModelOptions] = useState<string[]>([]);
  const [discovering, setDiscovering] = useState(false);
  const [caCommand, setCaCommand] = useState<string | null>(null);
  const [waitingForCaRefresh, setWaitingForCaRefresh] = useState(false);
  const [deleting, setDeleting] = useState<Model | null>(null);
  const [deletingBusy, setDeletingBusy] = useState(false);
  const [confirmDisableTakeover, setConfirmDisableTakeover] = useState(false);
  const [testingModelHashes, setTestingModelHashes] = useState<Set<string>>(() => new Set());
  const [modelTestResults, setModelTestResults] = useState<Map<string, CursorModelTestState>>(() => new Map());
  const [savingAndTesting, setSavingAndTesting] = useState(false);
  const [batchTesting, setBatchTesting] = useState(false);
  const [settingsGroup, setSettingsGroup] = useState<CursorModelGroup | null>(null);
  const [panelOpen, setPanelOpen] = useState(false);
  const [groupNameDraft, setGroupNameDraft] = useState("");
  const [groupBaseUrlDraft, setGroupBaseUrlDraft] = useState("");
  const [groupApiKeyDraft, setGroupApiKeyDraft] = useState("");
  const [groupSettingsBusy, setGroupSettingsBusy] = useState(false);
  const activeModelTests = useRef(new Map<string, { testId: string; controller: AbortController; cancelling: boolean }>());
  const caReady = cursorHarness?.ca === "ready";
  const cursorTakenOver = cursorHarness?.settings_applied ?? false;
  const takeoverLabel = cursorTakenOver ? t("关闭 Cursor 接管") : t("开启 Cursor 接管");
  const pluginModels = configuredPluginModels(plugins);
  const testTargets = [
    ...models.filter((model) => model.model_id.trim()).map((model) => ({ model_hash: model.model_hash, display_name: model.display_name })),
    ...pluginModels.map((model) => ({ model_hash: model.id, display_name: model.displayName })),
  ];
  useEffect(() => {
    if (caCommand) void api.copyCursorText(caCommand);
  }, [caCommand]);

  const initializeCa = async () => {
    const status = await appStore.initializeCursorCa();
    if (status?.ca === "untrusted" && status.ca_install_command) setCaCommand(status.ca_install_command);
  };
  const openNew = async () => {
    try {
      const defaults = await api.modelDefaults();
      const next = draftFromDefaults(defaults);
      next.model.sort_order = models.length + 1;
      setEditing(null);
      setDuplicateSource(null);
      setModelOptions([]);
      setDraft(next);
    } catch (cause) {
      message(errorText(cause));
    }
  };
  const openEdit = (model: Model) => {
    setEditing(model);
    setDuplicateSource(null);
    setModelOptions(model.model_id ? [model.model_id] : []);
    setDraft(draftFromModel(model));
  };
  const discover = async (): Promise<boolean> => {
    if (!draft) return false;
    setDiscovering(true);
    try {
      const source = editing ?? duplicateSource;
      const result = await api.discoverModels(discoveryInput(draft, source?.model_hash ?? null));
      setModelOptions([...new Set(result.models)]);
      return true;
    } catch (cause) {
      message(errorText(cause));
      return false;
    } finally {
      setDiscovering(false);
    }
  };
  const persist = async (): Promise<Model | null> => {
    if (!draft) return null;
    const hasSource = editing !== null || duplicateSource !== null;
    const input = draftInput(draft, !hasSource);
    if (editing) return appStore.updateCursorModel(editing.model_hash, input);
    if (duplicateSource) return appStore.duplicateCursorModel(duplicateSource.model_hash, input);
    return (await appStore.createModels([input]))?.[0] ?? null;
  };
  const reportStoreError = () => {
    const error = appStore.getSnapshot().error;
    if (error) message(error);
  };
  const save = async () => {
    const duplicating = duplicateSource !== null;
    try {
      const saved = await persist();
      if (!saved) {
        reportStoreError();
        return;
      }
      if (duplicating) message(t("模型已复制"));
      setDraft(null);
      setEditing(null);
      setDuplicateSource(null);
    } catch (cause) {
      message(errorText(cause));
    }
  };
  const savePluginOverride = async (input: PluginModelOverrideInput) => {
    setPluginSaving(true);
    try {
      const saved = await api.setPluginModelOverride(input);
      appStore.adoptPluginModel(saved);
      await appStore.refreshPlugins();
      setPluginEditing(null);
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setPluginSaving(false);
    }
  };
  const cancelModelTest = async (modelHash: string) => {
    const active = activeModelTests.current.get(modelHash);
    if (!active || active.cancelling) return;
    active.cancelling = true;
    active.controller.abort();
    try {
      await api.cancelModelTest(modelHash, active.testId);
    } catch (cause) {
      message(t("取消测试失败：{error}", { error: errorText(cause) }), { duration: 5000 });
    }
  };
  const cancelAllModelTests = async () => {
    await Promise.all([...activeModelTests.current.keys()].map((modelHash) => cancelModelTest(modelHash)));
  };
  const testModel = async (model: { model_hash: string; display_name: string }, notify = true): Promise<"success" | "failure" | "cancelled"> => {
    if (activeModelTests.current.has(model.model_hash)) {
      await cancelModelTest(model.model_hash);
      return "cancelled";
    }
    const active = { testId: crypto.randomUUID(), controller: new AbortController(), cancelling: false };
    activeModelTests.current.set(model.model_hash, active);
    setTestingModelHashes((current) => new Set(current).add(model.model_hash));
    try {
      const result = await api.testModel(model.model_hash, active.testId, active.controller.signal);
      setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "success", result }));
      if (notify) message(t("模型 {model} 连通性测试成功（{duration} ms）", { model: model.display_name, duration: result.duration_ms }));
      return "success";
    } catch (cause) {
      if (active.cancelling || active.controller.signal.aborted) {
        setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "cancelled" }));
        return "cancelled";
      }
      const error = errorText(cause);
      setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "error", error }));
      if (notify) message(t("连通性测试失败：{error}", { error }), { duration: 5000 });
      return "failure";
    } finally {
      if (activeModelTests.current.get(model.model_hash) === active) activeModelTests.current.delete(model.model_hash);
      setTestingModelHashes((current) => {
        const next = new Set(current);
        next.delete(model.model_hash);
        return next;
      });
    }
  };
  const saveAndTest = async () => {
    setSavingAndTesting(true);
    let saved: Model | null = null;
    let caught = false;
    const duplicating = duplicateSource !== null;
    try {
      saved = await persist();
    } catch (cause) {
      caught = true;
      message(errorText(cause));
    } finally {
      setSavingAndTesting(false);
    }
    if (!saved) {
      if (!caught) reportStoreError();
      return;
    }
    if (duplicating) message(t("模型已复制"));
    setEditing(saved);
    setDuplicateSource(null);
    setDraft(draftFromModel(saved));
    await testModel(saved);
    await appStore.refresh();
  };
  const testAllModels = async () => {
    if (!testTargets.length || batchTesting) return;
    setBatchTesting(true);
    try {
      const results = await Promise.all(testTargets.map((model) => testModel(model, false)));
      const successful = results.filter((result) => result === "success").length;
      const failed = results.filter((result) => result === "failure").length;
      const cancelled = results.filter((result) => result === "cancelled").length;
      message(cancelled > 0
        ? t("连通性测试已取消：成功 {successful}，失败 {failed}", { successful, failed })
        : failed === 0
          ? t("全部 {count} 个模型连通性测试成功", { count: testTargets.length })
          : t("连通性测试完成：成功 {successful}，失败 {failed}", { successful, failed }),
      { duration: failed === 0 && cancelled === 0 ? 2400 : 5000 });
    } finally {
      setBatchTesting(false);
    }
  };
  const duplicateModel = (model: Model) => {
    const names = new Set(models.map((item) => item.display_name));
    const baseName = t("{name} 副本", { name: model.display_name });
    let displayName = baseName;
    let suffix = 2;
    while (names.has(displayName)) {
      displayName = `${baseName} ${suffix}`;
      suffix += 1;
    }
    setEditing(null);
    setDuplicateSource(model);
    setModelOptions([]);
    setDraft(duplicateDraft(model, displayName, models.length + 1));
  };
  const deleteModel = async () => {
    if (!deleting || deletingBusy) return;
    const targetHash = deleting.model_hash;
    setDeletingBusy(true);
    try {
      if (!await appStore.deleteModel(targetHash)) {
        const snapshot = appStore.getSnapshot();
        // A stale 404 refreshes the authoritative state and removes this target.
        if (!snapshot.models.some((model) => model.model_hash === targetHash)) {
          setDeleting(null);
          if (snapshot.error) message(snapshot.error, { duration: 5000 });
        }
        return;
      }
      setDeleting(null);
      message(t("模型已删除"), { duration: 3000 });
    } finally {
      setDeletingBusy(false);
    }
  };
  const openGroupSettings = (group: CursorModelGroup) => {
    const initial = groupInitialValues(group);
    setGroupNameDraft(initial.name);
    setGroupBaseUrlDraft(initial.url);
    setGroupApiKeyDraft("");
    setSettingsGroup(group);
  };
  const saveGroupSettings = async () => {
    if (!settingsGroup) return;
    const group_name = groupNameDraft.trim();
    const base_url = groupBaseUrlDraft.trim();
    const api_key = groupApiKeyDraft.trim();
    const initial = groupInitialValues(settingsGroup);
    const groupNameChanged = group_name !== initial.name;
    const baseUrlChanged = base_url !== "" && base_url !== initial.url;
    if (!groupNameChanged && !baseUrlChanged && !api_key) {
      setSettingsGroup(null);
      return;
    }
    setGroupSettingsBusy(true);
    try {
      const updated = await appStore.updateCursorModels(settingsGroup.models.map((model) => {
        const input = targetFromModel(model);
        if (groupNameChanged) input.group_name = group_name || null;
        if (baseUrlChanged) input.base_url = base_url;
        if (api_key) input.api_key = { op: "replace", value: api_key };
        return { current_hash: model.model_hash, input };
      }));
      if (!updated) {
        reportStoreError();
        return;
      }
      setSettingsGroup(null);
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setGroupSettingsBusy(false);
    }
  };
  const reorderModels = useCallback(async (modelHashes: string[]) => {
    if (!await appStore.reorderCursorModels(modelHashes)) {
      message(appStore.getSnapshot().error || t("排序失败"));
    }
  }, [message]);

  const list = <CursorModelCards
    models={models}
    pluginModels={pluginModels}
    disabled={cursorBusy}
    testingModelHashes={testingModelHashes}
    testResults={modelTestResults}
    onTest={(model) => void testModel(model)}
    onEdit={openEdit}
    onDuplicate={duplicateModel}
    onDelete={setDeleting}
    onTestPluginModel={(model) => void testModel({ model_hash: model.id, display_name: model.displayName })}
    onEditPluginModel={setPluginEditing}
    onReorder={reorderModels}
    onGroupSettings={openGroupSettings}
  />;

  const refreshCa = async () => {
    await appStore.refresh();
    if (appStore.getSnapshot().cursorHarness?.ca !== "ready") setWaitingForCaRefresh(false);
  };
  const openCaTerminal = () => {
    if (caCommand) void api.openCursorCaInstallTerminal(caCommand).catch((cause) => message(errorText(cause)));
    setCaCommand(null);
    setWaitingForCaRefresh(true);
  };
  const content = <CursorCaProvider><CursorCaGate busy={cursorBusy} waitingForRefresh={waitingForCaRefresh} onInitialize={() => void initializeCa()} onRefresh={() => void refreshCa()}>
    <div className={styles.page}>
      <CursorModelProvider><CursorModelGate busy={cursorBusy} onAdd={() => void openNew()}>{list}</CursorModelGate></CursorModelProvider>
    </div>
  </CursorCaGate></CursorCaProvider>;

  const editorTestState = editing ? modelTestResults.get(editing.model_hash) : undefined;
  const editorTesting = Boolean(editing && testingModelHashes.has(editing.model_hash));
  const pluginEditorTestState = pluginEditing ? modelTestResults.get(pluginEditing.id) : undefined;
  const pluginEditorTesting = Boolean(pluginEditing && testingModelHashes.has(pluginEditing.id));
  const testBanner = draft && (editorTesting || editorTestState)
    ? <CursorModelTestResult state={editorTestState} testing={editorTesting} />
    : pluginEditing && (pluginEditorTesting || pluginEditorTestState)
      ? <CursorModelTestResult state={pluginEditorTestState} testing={pluginEditorTesting} />
      : undefined;
  const editorAction = draft
    ? <button type="button" className={controls.secondary} disabled={cursorBusy || savingAndTesting || (!editorTesting && !draft.model.model_id.trim())} onClick={() => void (editorTesting && editing ? cancelModelTest(editing.model_hash) : saveAndTest())}>{savingAndTesting ? t("处理中…") : editorTesting ? t("取消测试") : t("保存并测试")}</button>
    : pluginEditing
      ? <button type="button" className={controls.secondary} disabled={cursorBusy || pluginSaving} onClick={() => void (pluginEditorTesting ? cancelModelTest(pluginEditing.id) : testModel({ model_hash: pluginEditing.id, display_name: pluginEditing.displayName }))}>{pluginEditorTesting ? t("取消测试") : t("测试")}</button>
      : undefined;
  const providerCount = cursorModelGroups(models).length;
  const pluginCount = new Set(pluginModels.map((model) => model.pluginId)).size;
  const estimatedModelHeight = Math.max(
    380,
    Math.ceil((models.length + pluginModels.length) / 3) * 196 + (providerCount + pluginCount) * 56,
  );

  return <>
    <PageActions position="left">
      <div className={styles.takeoverActions}>
        <span className={styles.takeoverStatus} title={cursorHarness?.settings_error ?? undefined}>{cursorHarness?.integration === "degraded" ? t("接管状态异常") : cursorTakenOver ? t("已接管") : t("未接管")}</span>
        <TooltipTrigger label={takeoverLabel}>
          <Switch
            checked={cursorTakenOver}
            disabled={cursorBusy || (!cursorTakenOver && !caReady)}
            label={takeoverLabel}
            onChange={(enabled) => {
              if (enabled) void appStore.setCursorEnabled(true);
              else setConfirmDisableTakeover(true);
            }}
          />
        </TooltipTrigger>
        {testTargets.length > 0 && <div role="group" aria-label={t("操作")}>
          <button type="button" className={`${controls.secondary} ${controls.small}`} disabled={cursorBusy || (!batchTesting && testingModelHashes.size > 0)} onClick={() => void (batchTesting ? cancelAllModelTests() : testAllModels())}>{batchTesting ? t("取消全部测试") : t("一键测试")}</button>
        </div>}
      </div>
    </PageActions>
    <PageActions>
      <TooltipTrigger label={caReady ? t("添加模型") : t("请先初始化 CA")}><button className={controls.iconButton} aria-label={t("添加模型")} disabled={!caReady || cursorBusy} onClick={() => void openNew()}><Icon icon={addIcon} size="1.1em" /></button></TooltipTrigger>
      <TooltipTrigger label={t("Cursor 设置")}><button className={controls.iconButton} aria-label={t("Cursor 设置")} onClick={() => setPanelOpen(true)}><Icon icon={gearIcon} size="1.1em" /></button></TooltipTrigger>
    </PageActions>
    <PageContent title="Cursor" sections={[{ key: "cursor-settings", estimatedHeight: estimatedModelHeight, content }]} />
    <CursorSettingsPanel open={panelOpen} onClose={() => setPanelOpen(false)} />
    <ConfirmDialog
      open={confirmDisableTakeover}
      title={t("关闭 Cursor 接管？")}
      cancelLabel={t("取消")}
      confirmLabel={t("关闭接管")}
      onCancel={() => setConfirmDisableTakeover(false)}
      onConfirm={() => {
        setConfirmDisableTakeover(false);
        void appStore.setCursorEnabled(false);
      }}
    >
      <p>{t("关闭后将移除 Cursor 本地代理配置。登录官方账号无需关闭，BYOK 模型可与官方模型同时使用。")}</p>
    </ConfirmDialog>
    <Modal fullHeight open={draft !== null || pluginEditing !== null} title={editing || pluginEditing ? t("编辑模型") : t("添加模型")} banner={testBanner} busy={cursorBusy || savingAndTesting || pluginSaving} onClose={() => {
      if (editing && editorTesting) void cancelModelTest(editing.model_hash);
      if (pluginEditing && pluginEditorTesting) void cancelModelTest(pluginEditing.id);
      setDraft(null);
      setEditing(null);
      setDuplicateSource(null);
      setPluginEditing(null);
    }} onSubmit={() => { if (draft) void save(); else { try { pluginEditorRef.current?.save(); } catch (cause) { message(errorText(cause)); } } }} submitLabel={t("保存")} secondaryAction={editorAction}>
      {draft && <>
        <CursorModelEditor draft={draft} modelOptions={modelOptions} discovering={discovering} editingExisting={editing !== null || duplicateSource !== null} onChange={setDraft} onDiscover={discover} />
      </>}
      {pluginEditing && <PluginModelEditor ref={pluginEditorRef} model={pluginEditing} busy={pluginSaving} onSave={(input) => void savePluginOverride(input)} />}
    </Modal>
    <ConfirmDialog open={caCommand !== null} title={t("安装本地 CA")} cancelLabel={t("关闭")} confirmLabel={t("打开终端")} onCancel={() => setCaCommand(null)} onConfirm={openCaTerminal}>
      <div className={styles.editor}><strong>{t("需要授权安装证书")}</strong><span>{t("安装命令已复制。打开终端粘贴执行，并按提示输入密码。")}</span><pre className={styles.command}>{caCommand}</pre></div>
    </ConfirmDialog>
    <Modal open={settingsGroup !== null} title={t("供应商设置")} busy={groupSettingsBusy || cursorBusy} onClose={() => setSettingsGroup(null)} onSubmit={() => void saveGroupSettings()} submitLabel={t("保存")}>
      {settingsGroup && <div className={styles.editor}>
        <FormField label={t("供应商名称")} hint={t("应用于该供应商的全部模型，并作为 Cursor 模型选择器中的标签；留空时显示服务器域名。")}>
          <TextInput placeholder={settingsGroup.key} value={groupNameDraft} onChange={(event) => setGroupNameDraft(event.target.value)} />
        </FormField>
        <FormField label={t("服务器地址")} hint={t("留空保持各模型现有配置。")}>
          <TextInput placeholder={t("留空保持不变")} value={groupBaseUrlDraft} onChange={(event) => setGroupBaseUrlDraft(event.target.value)} />
        </FormField>
        <FormField label="API Key" hint={t("留空保持各模型现有配置。")}>
          <SecretTextInput placeholder={t("留空保持不变")} autoComplete="off" value={groupApiKeyDraft} onChange={(event) => setGroupApiKeyDraft(event.target.value)} />
        </FormField>
      </div>}
    </Modal>
    <ConfirmDialog open={deleting !== null} busy={deletingBusy} title={t("删除模型")} cancelLabel={t("取消")} confirmLabel={t("删除")} onCancel={() => setDeleting(null)} onConfirm={() => void deleteModel()}><p>{t("删除后，如果它是 Commit 当前所选模型，Commit 会切换为直连。")}</p></ConfirmDialog>
  </>;
}

/** 组内所有模型取值一致时返回该值,否则返回 null(表单留空表示保持不变)。 */
function groupInitialValues(group: CursorModelGroup) {
  return {
    name: group.models.find((model) => model.group_name?.trim())?.group_name?.trim() ?? "",
    url: sharedValue(group.models.map((model) => model.base_url)) ?? "",
  };
}

function sharedValue(values: string[]): string | null {
  const [first, ...rest] = values;
  if (first === undefined) return null;
  return rest.every((value) => value === first) ? first : null;
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}
