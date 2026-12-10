import { useEffect, useMemo, useRef, useState } from "react";
import {
  api,
  getDisabledPluginAccountIds,
  getDisabledPluginModelIds,
  setPluginAccountEnabled,
  setMultiplePluginModelsEnabled,
  pluginText,
  type PluginAddMethod,
  type PluginDescriptor,
  type PluginOAuthBegin,
  type PluginProviderDescriptor,
  type PluginResourceAction,
  type PluginResourceActionCard,
  type PluginResourceActionResult,
  type PluginResourceDescriptor,
  type PluginResourceView,
} from "../../shared/api";
import { useI18n } from "../../i18n/store";
import { appStore } from "../../shared/store/appStore";
import { Badge, StateBadge } from "../../shared/ui/Badge";
import { Button } from "../../shared/ui/Button";
import { Card } from "../../shared/ui/Card";
import row from "../../shared/ui/CardRow.module.scss";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import controls from "../../shared/ui/Controls.module.scss";
import { EmptyState } from "../../shared/ui/EmptyState";
import { FormField, TextInput } from "../../shared/ui/FormControls";
import { Icon } from "../../shared/ui/Icon";
import { refreshIcon, trashIcon } from "../../shared/ui/icons";
import { Modal } from "../../shared/ui/Modal";
import { Switch } from "../../shared/ui/Switch";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { ScrollableContent } from "../../shared/virtual/ScrollableContent";
import { formatInteger } from "../../shared/utils/numberFormat";
import styles from "./PluginResourcePanels.module.scss";

const PAGE_SIZE = 10;

export function PluginAddPanel({ plugin, onConfigured }: { plugin: PluginDescriptor; onConfigured: () => void }) {
  return <div className={styles.panel}>
    {plugin.resources.map((resource) => <ResourceAddSection
      key={resource.type}
      plugin={plugin}
      resource={resource}
      onConfigured={onConfigured}
    />)}
    {plugin.resources.length === 0 && <EmptyState plain>{t("该插件不需要添加资源")}</EmptyState>}
  </div>;
}

function ResourceAddSection({ plugin, resource, onConfigured }: {
  plugin: PluginDescriptor;
  resource: PluginResourceDescriptor;
  onConfigured: () => void;
}) {
  return <>
    {resource.add.map((method) => <OAuthMethodCard
      key={method.id}
      pluginId={plugin.id}
      resourceType={resource.type}
      method={method}
      onConfigured={onConfigured}
    />)}
  </>;
}

function OAuthMethodCard({ pluginId, resourceType, method, onConfigured }: {
  pluginId: string;
  resourceType: string;
  method: PluginAddMethod;
  onConfigured: () => void;
}) {
  const { locale } = useI18n();
  const [status, setStatus] = useState<"idle" | "starting" | "polling" | "success" | "error">("idle");
  const [begun, setBegun] = useState<PluginOAuthBegin | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const authorizationRef = useRef<ReturnType<typeof api.reserveOAuthUrl> | null>(null);
  const stopped = useRef(false);
  const copiedTimer = useRef<number | null>(null);

  useEffect(() => {
    stopped.current = false;
    return () => {
      stopped.current = true;
      authorizationRef.current?.close();
      if (copiedTimer.current !== null) window.clearTimeout(copiedTimer.current);
    };
  }, []);

  const copyCode = async (code: string) => {
    await api.copyCursorText(code).catch(() => undefined);
    if (stopped.current) return;
    setCopied(true);
    if (copiedTimer.current !== null) window.clearTimeout(copiedTimer.current);
    copiedTimer.current = window.setTimeout(() => setCopied(false), 2000);
  };

  useEffect(() => {
    if (!begun || status !== "polling") return;
    let timer = 0;
    const poll = async (intervalMs: number) => {
      if (stopped.current) return;
      try {
        const result = await api.pluginOAuthPoll(begun.sessionId);
        if (stopped.current) return;
        if (result.status === "pending") {
          timer = window.setTimeout(() => void poll(result.pollIntervalMs), Math.max(1000, result.pollIntervalMs));
          return;
        }
        if (result.status === "completed") {
          authorizationRef.current?.close();
          await appStore.refreshPlugins();
          if (stopped.current) return;
          if (result.modelSyncError) {
            setStatus("error");
            setError(t("账号已保存，但同步模型失败：{error}", { error: result.modelSyncError }));
            return;
          }
          setStatus("success");
          onConfigured();
          return;
        }
        setStatus("error");
        setError(result.message || t("授权被拒绝或已失败。"));
      } catch (cause) {
        if (stopped.current) return;
        setError(errorText(cause));
        timer = window.setTimeout(() => void poll(intervalMs), Math.max(1000, intervalMs));
      }
    };
    timer = window.setTimeout(() => void poll(begun.pollIntervalMs), Math.max(1000, begun.pollIntervalMs));
    return () => window.clearTimeout(timer);
  }, [begun, onConfigured, status]);

  const start = async () => {
    setStatus("starting");
    setError(null);
    const authorizationHosts = method.authorizationHosts ?? [];
    let authorization: ReturnType<typeof api.reserveOAuthUrl> | undefined;
    try {
      authorization = authorizationHosts.length > 0
        ? api.reserveOAuthUrl(authorizationHosts)
        : api.reserveExternalUrl();
      authorizationRef.current = authorization;
      const next = await api.pluginOAuthBegin(pluginId, resourceType, method.id);
      if (stopped.current) {
        authorization.close();
        return;
      }
      setBegun(next);
      setStatus("polling");
      if (next.userCode) await api.copyCursorText(next.userCode).catch(() => undefined);
      if (stopped.current) {
        authorization.close();
        return;
      }
      await authorization.navigate(next.verificationUrlComplete || next.verificationUrl);
    } catch (cause) {
      authorization?.close();
      if (stopped.current) return;
      setStatus("error");
      setError(errorText(cause));
    }
  };

  const userCode = begun?.userCode;
  return <Card className={styles.methodCard}>
    <strong>{pluginText(method.displayName, locale)}</strong>
    {method.description && <span className={row.hint}>{pluginText(method.description, locale)}</span>}
    {userCode && status === "polling" && <div className={styles.deviceCode}>
      <small>{t("设备验证码")}</small>
      <button type="button" className={`${controls.secondary} ${styles.deviceCodeValue}`} title={userCode} onClick={() => void copyCode(userCode)}>
        {userCode.startsWith("http") ? t("授权链接") : userCode}
      </button>
      <button type="button" className={controls.textButton} onClick={() => void copyCode(userCode)}>
        {copied ? t("已复制") : t("复制")}
      </button>
    </div>}
    <div className={controls.actionGroup}>
      <Button variant="primary" disabled={status === "starting" || status === "polling"} onClick={() => void start()}>
        {status === "starting" ? t("正在申请授权码…") : status === "polling" ? t("等待网页端确认授权中…") : t("开始登录")}
      </Button>
      {begun && status === "polling" && <Button onClick={() => void authorizationRef.current?.navigate(begun.verificationUrlComplete || begun.verificationUrl)}>{t("打开授权网页")}</Button>}
    </div>
    {status === "success" && <span className={styles.success}>{t("账号已保存。")}</span>}
    {error && <span className={row.error} role="alert">{error}</span>}
  </Card>;
}

export function PluginSettingsPanel({ plugin }: { plugin: PluginDescriptor }) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [activeProviderId, setActiveProviderId] = useState<string | null>(null);
  const [resourceAction, setResourceAction] = useState<{
    resource: PluginResourceDescriptor;
    item: PluginResourceView;
  } | null>(null);
  const [resourceActionResult, setResourceActionResult] = useState<PluginResourceActionResult | null>(null);
  const [resourceActionError, setResourceActionError] = useState<string | null>(null);

  const run = async (key: string, task: () => Promise<void>) => {
    setBusy(key);
    setError(null);
    try {
      await task();
      await appStore.refreshPlugins();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setBusy(null);
    }
  };

  useEffect(() => {
    let active = true;
    const autoRefreshResources = async () => {
      let didRefresh = false;
      for (const res of plugin.resources) {
        if (!res.canRefresh) continue;
        for (const item of res.resources) {
          if (!active) return;
          if (item.state.status === "invalid" || item.metrics.length === 0) {
            try {
              await api.refreshPluginResource(plugin.id, res.type, item.id);
              didRefresh = true;
            } catch {
              // ignore background refresh failure
            }
          }
        }
      }
      if (active && didRefresh) {
        await appStore.refreshPlugins();
      }
    };
    void autoRefreshResources();
    return () => { active = false; };
  }, [plugin.id]);

  if (activeProviderId) {
    const provider = plugin.providers.find((p) => p.id === activeProviderId);
    if (provider) {
      return <ProviderModelsView provider={provider} onBack={() => setActiveProviderId(null)} />;
    }
  }
  const executeResourceAction = async (
    target: { resource: PluginResourceDescriptor; item: PluginResourceView },
    action: PluginResourceAction,
    input: unknown = {},
  ) => {
    const key = `action:${target.item.id}:${action.id}`;
    setBusy(key);
    setResourceActionError(null);
    try {
      const result = await api.pluginResourceAction(
        plugin.id,
        target.resource.type,
        target.item.id,
        action.id,
        input,
      );
      setResourceActionResult(result);
      await appStore.refreshPlugins();
    } catch (cause) {
      setResourceActionError(errorText(cause));
    } finally {
      setBusy(null);
    }
  };

  const openResourceAction = (resource: PluginResourceDescriptor, item: PluginResourceView, action: PluginResourceAction) => {
    setResourceAction({ resource, item });
    setResourceActionResult(null);
    setResourceActionError(null);
    void executeResourceAction({ resource, item }, action);
  };

  return <div className={styles.panel}>
    {plugin.providers.map((provider) => <ProviderRow
      key={provider.id}
      provider={provider}
      busy={busy !== null}
      syncing={busy === `sync:${provider.id}`}
      onSync={() => void run(`sync:${provider.id}`, async () => {
        await api.syncPluginModels(plugin.id, provider.id);
      })}
      onViewModels={() => setActiveProviderId(provider.id)}
    />)}
    {plugin.resources.map((resource) => <ResourceList
      key={resource.type}
      resource={resource}
      busyKey={busy}
      onAction={(item, action) => openResourceAction(resource, item, action)}
      onRefresh={(item) => void run(`refresh:${item.id}`, async () => {
        await api.refreshPluginResource(plugin.id, resource.type, item.id);
      })}
      onDelete={(item) => void run(`delete:${item.id}`, async () => {
        await api.deletePluginResource(plugin.id, resource.type, item.id);
      })}
    />)}
    {error && <span className={row.error} role="alert">{error}</span>}
    {resourceAction && <ResourceActionModal
      action={resourceAction.resource.actions.find((item) => item.target === "resource") ?? null}
      cardAction={resourceAction.resource.actions.find((item) => item.target === "card") ?? null}
      result={resourceActionResult}
      busy={busy !== null}
      error={resourceActionError}
      onClose={() => setResourceAction(null)}
      onCardAction={(action, card) => void executeResourceAction(resourceAction, action, { cardId: card.id })}
    />}
  </div>;
}

function ProviderRow({ provider, busy, syncing, onSync, onViewModels }: {
  provider: PluginProviderDescriptor;
  busy: boolean;
  syncing: boolean;
  onSync: () => void;
  onViewModels: () => void;
}) {
  const { locale } = useI18n();
  const [disabledIds, setDisabledIds] = useState<Set<string>>(() => getDisabledPluginModelIds());

  useEffect(() => {
    const handleUpdate = () => setDisabledIds(getDisabledPluginModelIds());
    // `Activity` destroys effects while hidden but keeps the state, so the
    // first thing a revealed consumer does is re-read the shared cache.
    handleUpdate();
    window.addEventListener("cursor_plugin_models_changed", handleUpdate);
    return () => window.removeEventListener("cursor_plugin_models_changed", handleUpdate);
  }, []);

  const enabledCount = provider.models.filter((m) => !disabledIds.has(m.id)).length;

  return (
    <Card className={styles.providerCard}>
      <div className={styles.providerRow}>
        <div>
          <strong>{pluginText(provider.displayName, locale)}</strong>
          <span>
            {provider.providerType}
            {" · "}
            {provider.models.length > 0
              ? t("{enabled}/{total} 模型", { enabled: enabledCount, total: provider.models.length })
              : t("尚未同步模型")}
            {" · "}
            {provider.configured ? t("可调用") : t("未就绪")}
          </span>
        </div>
        <div className={`${controls.actionGroup} ${styles.rowActions}`}>
          {provider.models.length > 0 && (
            <Button size="small" onClick={onViewModels}>
              {t("查看模型")}
            </Button>
          )}
          {provider.hasModels && (
            <Button size="small" variant="primary" disabled={busy} onClick={onSync}>
              {syncing ? t("正在同步…") : t("同步模型")}
            </Button>
          )}
        </div>
      </div>
    </Card>
  );
}

function ProviderModelsView({ provider, onBack }: { provider: PluginProviderDescriptor; onBack: () => void }) {
  const { locale } = useI18n();
  const [search, setSearch] = useState("");
  const [disabledIds, setDisabledIds] = useState<Set<string>>(() => getDisabledPluginModelIds());
  const [modelError, setModelError] = useState<string | null>(null);

  useEffect(() => {
    const handleUpdate = () => setDisabledIds(getDisabledPluginModelIds());
    // `Activity` destroys effects while hidden but keeps the state, so the
    // first thing a revealed consumer does is re-read the shared cache.
    handleUpdate();
    window.addEventListener("cursor_plugin_models_changed", handleUpdate);
    return () => window.removeEventListener("cursor_plugin_models_changed", handleUpdate);
  }, []);

  const commitModels = (modelIds: string[], enabled: boolean) => {
    const write = setMultiplePluginModelsEnabled(modelIds, enabled);
    setDisabledIds(getDisabledPluginModelIds());
    setModelError(null);
    void (async () => {
      try {
        await write;
      } catch (cause) {
        setModelError(errorText(cause));
      } finally {
        // The server persists these flags, so read the catalog after the PUT settles;
        // a failure then reloads the server's actual state.
        await appStore.refreshPlugins();
      }
    })();
  };

  const toggleModel = (modelId: string) => {
    commitModels([modelId], getDisabledPluginModelIds().has(modelId));
  };

  const toggleAll = (enable: boolean) => {
    if (filteredModels.length === 0) return;
    commitModels(filteredModels.map((m) => m.id), enable);
  };

  const enabledCount = provider.models.filter((m) => !disabledIds.has(m.id)).length;

  const filteredModels = provider.models.filter((m) => {
    if (!search.trim()) return true;
    const q = search.toLowerCase();
    return m.displayName.toLowerCase().includes(q) || m.modelId.toLowerCase().includes(q);
  });

  return (
    <div className={styles.modelsView}>
      <div className={styles.modelsViewHeader}>
        <TooltipTrigger label={t("返回")}>
          <button type="button" className={controls.iconButton} onClick={onBack} aria-label={t("返回")}>
            <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round"><path d="M19 12H5M12 19l-7-7 7-7"/></svg>
          </button>
        </TooltipTrigger>
        <div className={styles.headerTitle}>
          <strong>{pluginText(provider.displayName, locale)}</strong>
          <span>{t("模型列表")}</span>
          <span className={styles.headerCountChip}>
            {enabledCount}/{provider.models.length}
          </span>
        </div>
      </div>
      <div className={styles.modelListToolbar}>
        <div className={styles.searchContainer}>
          <svg className={styles.searchIcon} width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></svg>
          <input
            type="text"
            placeholder={t("搜索模型…")}
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            className={styles.modelSearchInput}
          />
          {search && (
            <button type="button" className={`${controls.iconButton} ${styles.clearSearchBtn}`} onClick={() => setSearch("")} aria-label={t("清空")}>
              ✕
            </button>
          )}
        </div>
        <div className={controls.actionGroup}>
          <button type="button" disabled={filteredModels.length === 0} onClick={() => toggleAll(true)} className={`${controls.secondary} ${controls.small}`}>
            {t("全选")}
          </button>
          <button type="button" disabled={filteredModels.length === 0} onClick={() => toggleAll(false)} className={`${controls.secondary} ${controls.small}`}>
            {t("全不选")}
          </button>
        </div>
      </div>
      {modelError && <span className={row.error} role="alert">{modelError}</span>}
      <div className={styles.modelsViewList}>
        {filteredModels.map((m) => {
          const isEnabled = !disabledIds.has(m.id);

          // The row is the label, so a native checkbox keeps the whole row a single
          // click target; the shared Checkbox brings its own label and text.
          return (
            <label
              key={m.id}
              className={`${styles.modelItem} ${isEnabled ? styles.modelItemActive : styles.modelItemDisabled}`}
            >
              <input
                type="checkbox"
                checked={isEnabled}
                onChange={() => toggleModel(m.id)}
                className={styles.modelCheckbox}
                aria-label={pluginText(m.displayName, locale) || m.modelId}
              />
              <div className={styles.modelInfo}>
                <span className={styles.modelName} title={pluginText(m.displayName, locale) || m.modelId}>{pluginText(m.displayName, locale) || m.modelId}</span>
                <span className={styles.modelId} title={m.modelId}>{m.modelId}</span>
              </div>
            </label>
          );
        })}
        {filteredModels.length === 0 && <EmptyState plain>{t("暂无数据")}</EmptyState>}
      </div>
    </div>
  );
}

function ResourceList({ resource, busyKey, onAction, onRefresh, onDelete }: {
  resource: PluginResourceDescriptor;
  busyKey: string | null;
  onAction: (item: PluginResourceView, action: PluginResourceAction) => void;
  onRefresh: (item: PluginResourceView) => void;
  onDelete: (item: PluginResourceView) => void;
}) {
  const { locale } = useI18n();
  const [query, setQuery] = useState("");
  const [page, setPage] = useState(1);
  const filtered = useMemo(
    () => resource.resources.filter((item) => item.displayName.toLowerCase().includes(query.trim().toLowerCase())),
    [resource.resources, query],
  );
  const pageCount = Math.max(1, Math.ceil(filtered.length / PAGE_SIZE));
  const visible = filtered.slice((Math.min(page, pageCount) - 1) * PAGE_SIZE, Math.min(page, pageCount) * PAGE_SIZE);

  useEffect(() => setPage(1), [query]);

  return <FormField as="div" label={pluginText(resource.displayName, locale)}>
    <div className={styles.resourceSection}>
      {resource.resources.length > PAGE_SIZE && <div className={styles.toolbar}>
        <TextInput aria-label={t("搜索资源")} placeholder={t("搜索资源")} value={query} onChange={(event) => setQuery(event.target.value)} />
      </div>}
      <ScrollableContent className={styles.resourceScroller} contentClassName={styles.resourceList}>
        {visible.map((item) => {
          const isRefreshing = busyKey === `refresh:${item.id}`;
          const isDeleting = busyKey === `delete:${item.id}`;
          return <ResourceRow
            key={item.id}
            item={item}
            actions={resource.actions.filter((action) => action.target === "resource")}
            onAction={(action) => onAction(item, action)}
            canRefresh={resource.canRefresh}
            isRefreshing={isRefreshing}
            isDeleting={isDeleting}
            disabled={isRefreshing || isDeleting}
            onRefresh={() => onRefresh(item)}
            onDelete={() => onDelete(item)}
          />;
        })}
        {visible.length === 0 && <EmptyState plain>{t("还没有资源，请先添加。")}</EmptyState>}
      </ScrollableContent>
      {pageCount > 1 && <div className={styles.pagination}>
        <Button size="small" disabled={page <= 1} onClick={() => setPage((current) => current - 1)}>{t("上一页")}</Button>
        <span>{t("第 {page} / {total} 页", { page: Math.min(page, pageCount), total: pageCount })}</span>
        <Button size="small" disabled={page >= pageCount} onClick={() => setPage((current) => current + 1)}>{t("下一页")}</Button>
      </div>}
    </div>
  </FormField>;
}

function ResourceRow({ item, actions, canRefresh, isRefreshing, isDeleting, disabled, onAction, onRefresh, onDelete }: {
  item: PluginResourceView;
  actions: PluginResourceAction[];
  canRefresh: boolean;
  isRefreshing: boolean;
  isDeleting: boolean;
  disabled: boolean;
  onAction: (action: PluginResourceAction) => void;
  onRefresh: () => void;
  onDelete: () => void;
}) {
  const { locale } = useI18n();
  const [disabledAccountIds, setDisabledAccountIds] = useState<Set<string>>(() => getDisabledPluginAccountIds());
  const [accountError, setAccountError] = useState<string | null>(null);

  useEffect(() => {
    const handleUpdate = () => setDisabledAccountIds(getDisabledPluginAccountIds());
    // `Activity` keeps state but destroys effects, so a revealed row must re-read
    // the cache before subscribing.
    handleUpdate();
    window.addEventListener("cursor_plugin_accounts_changed", handleUpdate);
    return () => window.removeEventListener("cursor_plugin_accounts_changed", handleUpdate);
  }, []);

  const isEnabled = !disabledAccountIds.has(item.id);

  const toggleAccount = (checked: boolean) => {
    const write = setPluginAccountEnabled(item.id, checked);
    setDisabledAccountIds(getDisabledPluginAccountIds());
    setAccountError(null);
    void (async () => {
      try {
        await write;
      } catch (cause) {
        setAccountError(errorText(cause));
      } finally {
        // The last disabled account changes how the server derives `configured`, so
        // reload the catalog after the PUT settles; failure reloads the server state.
        await appStore.refreshPlugins();
      }
    })();
  };

  return <Card
    className={`${styles.resourceRow} ${!isEnabled ? styles.resourceRowDisabled : ""}`}
    onClick={(event) => {
      if (disabled) return;
      const target = event.target as HTMLElement;
      if (target.closest("button, a, input, select, textarea")) return;
      toggleAccount(!isEnabled);
    }}
  >
    <div className={styles.resourceIdentity}>
      <Switch
        checked={isEnabled}
        disabled={disabled}
        label={item.displayName}
        onChange={toggleAccount}
      />
      <div className={styles.resourceText}>
        <div className={styles.resourceHeaderLine}>
          <strong>{item.displayName}</strong>
          {item.tier && <Badge className={item.tier === "FREE" ? styles.tierBadge : [styles.tierBadge, styles.tierPro].join(" ")}>{item.tier}</Badge>}
        </div>
        {item.metrics.length > 0 && (
          <div className={styles.metricsRow}>
            {item.metrics.map((metric) => {
              const label = pluginText(metric.label, locale);
              const valueText = metric.unit === "count"
                ? metric.total
                  ? `${formatInteger(metric.value)}/${formatInteger(metric.total)}`
                  : formatInteger(metric.value)
                : `${Math.round(metric.value)}%`;
              const title = metric.resetAtMs
                ? t("{time} 重置", { time: formatActionDate(metric.resetAtMs, locale) })
                : t("重置时间未知");
              return <Badge key={metric.id} title={title}>
                <span className={styles.metricPrefix}>{label}</span>
                <span className={styles.metricValue}>{valueText}</span>
              </Badge>;
            })}
          </div>
        )}
        {item.state.message && <span className={item.state.status === "invalid" ? row.error : row.hint} role={item.state.status === "invalid" ? "alert" : undefined}>{item.state.message}</span>}
        {accountError && <span className={row.error} role="alert">{accountError}</span>}
      </div>
    </div>
    <div className={`${controls.actionGroup} ${styles.rowActions}`}>
      <ResourceStatusBadge isEnabled={isEnabled} state={item.state} />
      {canRefresh && (
        <TooltipTrigger label={t("刷新")}>
          <button
            type="button"
            className={controls.iconButton}
            disabled={disabled}
            onClick={onRefresh}
            aria-label={t("刷新")}
          >
            <Icon icon={refreshIcon} size="1.05em" className={isRefreshing ? controls.spin : ""} />
          </button>
        </TooltipTrigger>
      )}
      <TooltipTrigger label={t("删除")}>
        <button
          type="button"
          className={`${controls.iconButton} ${controls.danger}`}
          disabled={disabled || isDeleting}
          onClick={onDelete}
          aria-label={t("删除")}
        >
          <Icon icon={trashIcon} size="1.05em" />
        </button>
      </TooltipTrigger>
      {actions.map((action) => <Button key={action.id} size="small" disabled={disabled} onClick={() => onAction(action)}>{pluginText(action.displayName, locale)}</Button>)}
    </div>
  </Card>;
}

function ResourceActionModal({ action, cardAction, result, busy, error, onClose, onCardAction }: {
  action: PluginResourceAction | null;
  cardAction: PluginResourceAction | null;
  result: PluginResourceActionResult | null;
  busy: boolean;
  error: string | null;
  onClose: () => void;
  onCardAction: (action: PluginResourceAction, card: PluginResourceActionCard) => void;
}) {
  const { locale } = useI18n();
  const [pendingCard, setPendingCard] = useState<PluginResourceActionCard | null>(null);
  const title = result ? pluginText(result.title, locale) : action ? pluginText(action.displayName, locale) : t("资源详情");
  const cardActions = cardAction ? [cardAction] : [];

  return <>
    <Modal compact open title={title} busy={busy} onClose={onClose} submitLabel={t("关闭")} onSubmit={onClose}>
      <div className={styles.actionBody}>
        {result?.description && <span className={row.hint}>{pluginText(result.description, locale)}</span>}
        {busy && <EmptyState plain>{t("正在加载…")}</EmptyState>}
        {error && <span className={row.error} role="alert">{error}</span>}
        {!busy && !error && result && result.cards.length === 0 && <EmptyState plain>{t("没有可用的重置卡。")}</EmptyState>}
        {!busy && !error && result && <div className={styles.actionCardList}>
        {result.cards.map((card) => <Card key={card.id} className={styles.actionCard}>
          <div className={styles.actionCardMain}>
            <strong>{pluginText(card.title, locale)}</strong>
            {card.status && <span>{formatActionStatus(card.status, locale)}</span>}
            {card.grantedAtMs !== null && card.grantedAtMs !== undefined && <span>{t("发放时间：{time}", { time: formatActionDate(card.grantedAtMs, locale) })}</span>}
            {card.expiresAtMs !== null && card.expiresAtMs !== undefined && <span>{t("到期时间：{time}", { time: formatActionDate(card.expiresAtMs, locale) })}</span>}
            {card.fields.map((field) => <span key={field.id}>{pluginText(field.label, locale)}: {field.value}</span>)}
          </div>
          {cardActions.length > 0 && <div className={controls.actionGroup}>
            {cardActions.map((cardActionItem) => <Button
              key={cardActionItem.id}
              size="small"
              disabled={busy || card.status !== "available"}
              onClick={() => cardActionItem.destructive ? setPendingCard(card) : onCardAction(cardActionItem, card)}
            >{pluginText(cardActionItem.displayName, locale)}</Button>)}
          </div>}
        </Card>)}
      </div>}
      </div>
    </Modal>
    {pendingCard && cardAction && <ConfirmDialog
      open
      title={t("使用重置卡")}
      busy={busy}
      confirmLabel={t("确认使用")}
      onCancel={() => setPendingCard(null)}
      onConfirm={() => {
        const card = pendingCard;
        setPendingCard(null);
        onCardAction(cardAction, card);
      }}
    >
      <p>{t("使用后会立即消耗这张重置卡，无法恢复。")}</p>
      <strong>{pluginText(pendingCard.title, locale)}</strong>
    </ConfirmDialog>}
  </>;
}

function formatActionStatus(status: PluginResourceActionCard["status"], locale: string) {
  const value = typeof status === "string" ? status : pluginText(status, locale);
  switch (value.toLowerCase()) {
    case "available": return t("可用");
    case "redeemed":
    case "used": return t("已使用");
    case "expired": return t("已过期");
    default: return value;
  }
}

function formatActionDate(value: number, locale: string) {
  return new Date(value).toLocaleString(locale);
}

function ResourceStatusBadge({ isEnabled = true, state }: { isEnabled?: boolean; state: PluginResourceView["state"] }) {
  if (!isEnabled) return <StateBadge tone="neutral">{t("已停用")}</StateBadge>;
  if (state.status === "cooling") return <StateBadge tone="warning" title={state.message ?? undefined}>{t("冷却中")}</StateBadge>;
  if (state.status === "invalid") return <StateBadge tone="danger" title={state.message ?? undefined}>{t("已失效")}</StateBadge>;
  return <StateBadge tone="success">{t("可用")}</StateBadge>;
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}
