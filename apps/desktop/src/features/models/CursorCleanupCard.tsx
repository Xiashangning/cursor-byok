import { useCallback, useEffect, useMemo, useState } from "react";
import { api, type CursorCleanupPlan, type CursorCleanupScan } from "../../shared/api";
import { Button } from "../../shared/ui/Button";
import row from "../../shared/ui/CardRow.module.scss";
import { Checkbox } from "../../shared/ui/Checkbox";
import controls from "../../shared/ui/Controls.module.scss";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import { formatBytes } from "../settings/formatBytes";
import { defaultSelection, SessionList, SessionPreview } from "./CursorCleanupPreview";
import { CleanupConfirm } from "./CursorCleanupConfirm";
import { CursorCleanupAdvanced, type CleanupOptions } from "./CursorCleanupAdvanced";
import styles from "./CursorCleanupCard.module.scss";

const DEFAULT_OPTIONS: CleanupOptions = {
  cache: true,
  browser: false,
  history: false,
  aiTracking: false,
};

export function CursorCleanupCard() {
  const message = useMessage();
  const [scan, setScan] = useState<CursorCleanupScan | null>(null);
  const [scanning, setScanning] = useState(false);
  const [scanError, setScanError] = useState<string>();
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const [focused, setFocused] = useState<string>();
  const [options, setOptions] = useState<CleanupOptions>(DEFAULT_OPTIONS);
  const [plan, setPlan] = useState<CursorCleanupPlan | null>(null);
  const [planning, setPlanning] = useState(false);
  const [applying, setApplying] = useState(false);

  const load = useCallback(async () => {
    setScanning(true);
    setScanError(undefined);
    setPlan(null);
    try {
      const value = await api.cursorCleanupScan();
      setScan(value);
      setSelected(defaultSelection(value.sessions));
      setFocused(value.sessions[0]?.id);
    } catch (cause) {
      setScan(null);
      setScanError(errorText(cause));
    } finally {
      setScanning(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const sessions = scan?.sessions ?? [];
  const focusedSession = useMemo(
    () => sessions.find((session) => session.id === focused) ?? sessions[0],
    [sessions, focused],
  );
  const busy = scanning || planning || applying;
  // A running Cursor refuses the deletion server-side, so the action is disabled
  // instead of surfacing a separate warning row.
  const cannotApply = busy || Boolean(scan?.cursor_running);
  const allSelected = sessions.length > 0 && selected.size === sessions.length;
  const alwaysOnWork = Boolean(scan && (
    scan.orphan_database_rows > 0
    || scan.orphan_layout_rows > 0
    || scan.recent_workspace_entries > 0
    || scan.stale_workspace_files > 0
  ));
  const nothingToDelete = selected.size === 0
    && !options.cache
    && !options.browser
    && !options.history
    && !options.aiTracking
    && !alwaysOnWork;

  const toggle = (id: string, checked: boolean) => {
    setSelected((current) => {
      const next = new Set(current);
      if (checked) next.add(id);
      else next.delete(id);
      return next;
    });
    setPlan(null);
  };
  const selectAll = (checked: boolean) => {
    setSelected(checked ? new Set(sessions.map((session) => session.id)) : new Set());
    setPlan(null);
  };
  const request = () => ({
    ids: [...selected],
    include_cache: options.cache,
    include_browser: options.browser,
    include_history: options.history,
    include_ai_tracking: options.aiTracking,
  });

  const buildPlan = async () => {
    if (planning) return;
    setPlanning(true);
    try {
      setPlan(await api.cursorCleanupPlan(request()));
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setPlanning(false);
    }
  };

  const apply = async () => {
    if (applying || !plan) return;
    setApplying(true);
    try {
      const applied = await api.cursorCleanupApply(plan);
      setPlan(null);
      const files = applied.files + applied.cache_files + applied.browser_files
        + applied.history_files + applied.ai_tracking_files + applied.stale_workspace_files
        + applied.project_files;
      const size = applied.bytes + applied.cache_bytes + applied.browser_bytes
        + applied.history_bytes + applied.ai_tracking_bytes + applied.stale_workspace_bytes
        + applied.project_bytes;
      message(t("清理完成：删除 {conversations} 个会话、{files} 个文件（共 {size}）", {
        conversations: applied.conversations,
        files,
        size: formatBytes(size),
      }));
      await load();
    } catch (cause) {
      message(errorText(cause));
      setPlan(null);
    } finally {
      setApplying(false);
    }
  };

  const planButton = (
    <Button variant="primary" disabled={cannotApply || nothingToDelete || !scan} onClick={() => void buildPlan()}>
      {planning ? t("处理中…") : t("预览并清理")}
    </Button>
  );

  return <>
    <TitledCard
      title={t("清理会话数据")}
      action={<span className={styles.actions}>
        <CursorCleanupAdvanced options={options} scan={scan} busy={busy} onChange={(next) => { setOptions(next); setPlan(null); }} />
        <button type="button" className={controls.textButton} disabled={busy} onClick={() => void load()}>{scanning ? t("扫描中…") : t("重新扫描")}</button>
      </span>}
    >
      <div className={row.group}>
        <small className={row.hint}>{t("永久删除选中的 Cursor 会话、孤立数据和可重建缓存。执行前需完全退出 Cursor。")}</small>
        {scanError && <p className={row.error} role="alert">{scanError}</p>}
        {sessions.length === 0 && <>
          {scan && !scanError && <p className={row.hint}>{t("没有可清理的会话。")}</p>}
          <div className={styles.footer}>{planButton}</div>
        </>}
        {sessions.length > 0 && <>
          <div className={styles.toolbar}>
            <Checkbox label={allSelected ? t("全不选") : t("全选")} checked={allSelected} disabled={busy} onChange={selectAll} />
            <span className={styles.count}>{t("已选 {count} / {total}", { count: selected.size, total: sessions.length })}</span>
          </div>
          <div className={styles.split}>
            <SessionList
              sessions={sessions}
              selected={selected}
              focusedId={focusedSession?.id}
              busy={busy}
              onToggle={toggle}
              onFocus={setFocused}
            />
            <div className={styles.side}>
              <SessionPreview session={focusedSession} />
              <div className={styles.footer}>
                {planButton}
              </div>
            </div>
          </div>
        </>}
      </div>
    </TitledCard>
    <CleanupConfirm
      plan={plan}
      busy={applying}
      onCancel={() => setPlan(null)}
      onConfirm={() => void apply()}
    />
  </>;
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}
