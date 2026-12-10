import { useEffect, useState } from "react";
import { useI18n } from "../../i18n/store";
import type { CursorCleanupPlan } from "../../shared/api";
import { TextInput } from "../../shared/ui/FormControls";
import { Modal } from "../../shared/ui/Modal";
import { formatBytes } from "../settings/formatBytes";
import styles from "./CursorCleanupCard.module.scss";

/** Shows exactly what the plan deletes and requires the confirm phrase to run it. */
export function CleanupConfirm({ plan, busy, onCancel, onConfirm }: {
  plan: CursorCleanupPlan | null;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { locale } = useI18n();
  const [phrase, setPhrase] = useState("");
  useEffect(() => setPhrase(""), [plan]);
  const confirmed = phrase.trim().toUpperCase() === (locale === "zh-CN" ? "清空" : "DELETE");

  return <Modal
    open={plan !== null}
    title={t("确认永久清理？")}
    role="alertdialog"
    busy={busy}
    closeLabel={t("取消")}
    submitLabel={t("永久清理")}
    submitDisabled={!confirmed}
    onClose={onCancel}
    onSubmit={onConfirm}
  >
    {plan && <div className={styles.confirm}>
      <ul>
        <li>{t("{count} 个会话（含子代理）", { count: plan.conversations })}</li>
        <li>{t("{files} 个文件，{size}", { files: plan.files, size: formatBytes(plan.bytes) })}</li>
        <li>{t("{rows} 条会话数据库记录（不含搜索索引）；保留共享内容块。", { rows: plan.database_rows })}</li>
        {plan.orphan_database_rows > 0 && <li>{t("孤立数据库记录 {rows} 条，{size}", { rows: plan.orphan_database_rows, size: formatBytes(plan.orphan_database_bytes) })}</li>}
        {plan.orphan_layout_rows > 0 && <li>{t("布局残留 {rows} 条，{size}", { rows: plan.orphan_layout_rows, size: formatBytes(plan.orphan_layout_bytes) })}</li>}
        {(plan.recent_workspace_entries > 0 || plan.stale_workspace_files > 0) && <li>{t("失效工作区 {files} 个文件，最近工作区 {entries} 条记录", { files: plan.stale_workspace_files, entries: plan.recent_workspace_entries })}</li>}
        {plan.project_files > 0 && <li>{t("项目缓存与退役数据 {files} 个文件，{size}", { files: plan.project_files, size: formatBytes(plan.project_bytes) })}</li>}
        {plan.cache_files > 0 && <li>{t("缓存与日志 {files} 个文件，{size}", { files: plan.cache_files, size: formatBytes(plan.cache_bytes) })}</li>}
        {plan.browser_files > 0 && <li>{t("内嵌浏览器数据 {files} 个文件，{size}（将退出网页登录）", { files: plan.browser_files, size: formatBytes(plan.browser_bytes) })}</li>}
        {plan.history_files > 0 && <li>{t("本地文件历史 {files} 个文件，{size}", { files: plan.history_files, size: formatBytes(plan.history_bytes) })}</li>}
        {plan.ai_tracking_files > 0 && <li>{t("AI 代码归属数据 {files} 个文件，{size}", { files: plan.ai_tracking_files, size: formatBytes(plan.ai_tracking_bytes) })}</li>}
      </ul>
      <p>{t("此操作不可撤销。")}</p>
      <label className={styles.phraseField}>
        <span>{t("输入“清空”以确认")}</span>
        <TextInput value={phrase} disabled={busy} autoComplete="off" spellCheck={false} onChange={(event) => setPhrase(event.target.value)} />
      </label>
    </div>}
  </Modal>;
}
