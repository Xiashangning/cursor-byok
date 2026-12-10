import { useEffect, useState } from "react";
import { api, type StorageStatistics } from "../../shared/api";
import { useI18n } from "../../i18n/store";
import { hasNativeAppLifecycle } from "../../shared/native/appLifecycle";
import { appStore } from "../../shared/store/appStore";
import { Button } from "../../shared/ui/Button";
import row from "../../shared/ui/CardRow.module.scss";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import { Modal } from "../../shared/ui/Modal";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import { formatBytes } from "./formatBytes";
import styles from "./StorageSettingsCard.module.scss";

export function StorageSettingsCard() {
  const message = useMessage();
  const { locale } = useI18n();
  const native = hasNativeAppLifecycle();
  const [storage, setStorage] = useState<StorageStatistics | null>(null);
  const [loadError, setLoadError] = useState<string>();
  const [confirmCleanup, setConfirmCleanup] = useState(false);
  const [cleaning, setCleaning] = useState(false);
  const [resetOpen, setResetOpen] = useState(false);
  const [confirmation, setConfirmation] = useState("");
  const [resetBusy, setResetBusy] = useState(false);
  const [resetError, setResetError] = useState<string>();

  useEffect(() => {
    let active = true;
    void api.statisticsStorage()
      .then((value) => { if (active) setStorage(value); })
      .catch((cause) => { if (active) setLoadError(errorText(cause)); });
    return () => { active = false; };
  }, []);

  const clean = async () => {
    try {
      setCleaning(true);
      const cleaned = await api.cleanStorage();
      setStorage(cleaned.storage);
      setConfirmCleanup(false);
      await appStore.refresh();
      message(t("缓存已清理，释放 {size}", { size: formatBytes(cleaned.freed_bytes) }));
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setCleaning(false);
    }
  };

  const openReset = () => {
    setConfirmation("");
    setResetError(undefined);
    setResetOpen(true);
  };

  const confirmed = confirmation.trim().toUpperCase() === (locale === "zh-CN" ? "清空" : "DELETE");

  const reset = async () => {
    if (!confirmed || resetBusy) return;
    setResetBusy(true);
    setResetError(undefined);
    try {
      await api.requestStorageReset();
      // The desktop exits after accepting the reset; keep the dialog locked so a
      // second request cannot be sent before the window closes.
    } catch (cause) {
      setResetError(errorText(cause));
      setResetBusy(false);
    }
  };

  return <>
    <TitledCard title={t("存储空间")}>
      <div className={row.group}>
        {loadError && <p className={row.error} role="alert">{loadError}</p>}
        <dl className={row.stats}>
          <div>
            <dt>{t("应用数据")}</dt>
            <dd>{storage ? formatBytes(storage.total_bytes) : t("计算中…")}</dd>
          </div>
          <div>
            <dt>{t("数据库")}</dt>
            <dd>{storage ? formatBytes(storage.bytes) : t("计算中…")}</dd>
          </div>
          <div>
            <dt>{t("缓存与日志")}</dt>
            <dd>{storage ? formatBytes(storage.cache_bytes) : t("计算中…")}</dd>
          </div>
        </dl>
        <div className={styles.cleanup}>
          <Button onClick={() => setConfirmCleanup(true)}>{t("清理缓存")}</Button>
          <small className={row.hint}>{t("删除调用正文、网页缓存和日志，保留调用汇总、模型与设置。")}</small>
        </div>
        <div className={styles.danger}>
          <div className={styles.dangerAction}>
            <Button className={styles.dangerButton} disabled={!native} onClick={openReset}>{t("完整清理")}</Button>
            {!native && <small className={[row.hint, styles.disabledHint].join(" ")}>{t("完整清空需要在桌面应用中执行。")}</small>}
          </div>
          <p className={row.hint}>{t("删除全部调用记录、缓存和可安全结算的 worktree，保留模型、插件与设置。")}</p>
        </div>
      </div>
    </TitledCard>

    <ConfirmDialog
      open={confirmCleanup}
      title={t("清理缓存？")}
      busy={cleaning}
      confirmLabel={t("清理缓存")}
      onCancel={() => setConfirmCleanup(false)}
      onConfirm={() => void clean()}
    >
      <p className={row.hint}>{t("删除调用正文、网页缓存和日志，保留调用汇总、模型与设置。")}</p>
    </ConfirmDialog>

    <Modal
      open={resetOpen}
      title={t("完整清空数据？")}
      role="alertdialog"
      busy={resetBusy}
      submitLabel={t("完整清理")}
      closeLabel={t("取消")}
      submitDisabled={!confirmed}
      onClose={() => setResetOpen(false)}
      onSubmit={() => void reset()}
    >
      <div className={styles.resetContent}>
        <section>
          <h3 className={row.subheading}>{t("将删除")}</h3>
          <ul>
            <li>{t("全部调用汇总、请求正文和响应正文")}</li>
            <li>{t("对话路由")}</li>
            <li>{t("可安全结算的 worktree")}</li>
            <li>{t("网页缓存与嵌入模型")}</li>
            <li>{t("规则本地副本、日志与 local-loop 状态")}</li>
          </ul>
        </section>
        <section>
          <h3 className={row.subheading}>{t("保留")}</h3>
          <ul>
            <li>{t("模型配置")}</li>
            <li>{t("插件、账户及其数据")}</li>
            <li>{t("服务设置、端口和代理")}</li>
            <li>{t("本地 CA")}</li>
            <li>{t("Cursor 自身数据")}</li>
          </ul>
        </section>
        <p className={row.hint}>{t("删除前会检查所有 worktree。存在未提交改动、submodule 或无法验证的 worktree 时，不会删除任何数据。")}</p>
        <p className={row.hint}>{t("完成后应用会自动重启。")}</p>
        {resetError && <p className={row.error} role="alert">{resetError}</p>}
        <label className={styles.confirmField}>
          <span>{t("输入“清空”以确认")}</span>
          <input
            value={confirmation}
            disabled={resetBusy}
            autoComplete="off"
            spellCheck={false}
            onChange={(event) => setConfirmation(event.target.value)}
          />
        </label>
      </div>
    </Modal>
  </>;
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}