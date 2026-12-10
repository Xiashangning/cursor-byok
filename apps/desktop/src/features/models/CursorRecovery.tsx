import { useState } from "react";
import { api } from "../../shared/api";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { Button } from "../../shared/ui/Button";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import { EmptyState } from "../../shared/ui/EmptyState";
import styles from "./CursorSettings.module.scss";

/** Explicit recovery UI; it never reinterprets an unreadable backup as defaults. */
export function CursorRecovery() {
  const { cursorHarness } = useAppStore();
  const [confirmRebuild, setConfirmRebuild] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (!cursorHarness) return null;
  const invalidCa = cursorHarness.ca === "invalid";
  if (!invalidCa && cursorHarness.integration !== "degraded") return null;
  const execute = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.rebuildCursorCa();
      setConfirmRebuild(false);
      await appStore.refresh();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally { setBusy(false); }
  };
  return <>
    <EmptyState title={t("接管状态异常")}>
      {[cursorHarness.ca_error, cursorHarness.backup_error, cursorHarness.settings_error, error].filter(Boolean).map((text, index) => <span className={styles.recoveryError} key={index} role="alert">{text}</span>)}
      {invalidCa && <span className={styles.gateAction}>
        <Button disabled={busy || Boolean(cursorHarness.proxy_url)} onClick={() => setConfirmRebuild(true)}>{t("重建本地 CA")}</Button>
      </span>}
    </EmptyState>
    <ConfirmDialog open={confirmRebuild} title={t("重建本地 CA")} busy={busy} confirmLabel={t("确认")} onCancel={() => setConfirmRebuild(false)} onConfirm={() => void execute()}>
      <p>{t("将生成新的证书和私钥，需要重新在系统中信任；不会修改系统信任库。请先关闭接管。")}</p>
    </ConfirmDialog>
  </>;
}
