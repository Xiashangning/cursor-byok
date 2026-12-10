import { useState } from "react";
import type { ProxySettings, ProxySettingsInput } from "../../shared/api";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import { Button } from "../../shared/ui/Button";
import row from "../../shared/ui/CardRow.module.scss";
import { Checkbox } from "../../shared/ui/Checkbox";
import controls from "../../shared/ui/Controls.module.scss";
import { TextInput } from "../../shared/ui/FormControls";
import { Select } from "../../shared/ui/Select";
import { TitledCard } from "../../shared/ui/TitledCard";
import styles from "./ProxySettingsCard.module.scss";

export function ProxySettingsCard({
  settings,
  draft,
  editing,
  saving,
  onDraftChange,
  onEdit,
  onCancel,
  onSave,
  error,
  onReset,
}: {
  settings: ProxySettings | null;
  draft: ProxySettingsInput;
  editing: boolean;
  saving: boolean;
  onDraftChange: (draft: ProxySettingsInput) => void;
  onEdit: () => void;
  onCancel: () => void;
  onSave: () => void;
  error?: string;
  onReset: () => void;
}) {
  const [confirmReset, setConfirmReset] = useState(false);
  const custom = draft.mode === "custom";
  const modeLabel = (mode: ProxySettingsInput["mode"]) => mode === "default" ? t("默认") : t("自定义");
  const action = editing ? (
    <div className={controls.actionGroup}>
      <Button size="small" disabled={saving} onClick={onCancel}>{t("取消")}</Button>
      <Button variant="primary" size="small" disabled={saving} onClick={onSave}>{saving ? t("保存中…") : t("保存")}</Button>
    </div>
  ) : (
    <button type="button" className={controls.textButton} disabled={!settings && !error} onClick={onEdit}>
      {error ? t("完整替换代理配置") : t("编辑")}
    </button>
  );

  return <TitledCard title={t("代理设置")} action={action}>
    {error && <div className={row.row}>
      <div className={row.details}>
        <span className={row.error} role="alert">{error}</span>
        <small className={row.hint}>{t("代理配置无法读取，请填写新配置或重置。")}</small>
      </div>
      <Button className={styles.resetButton} disabled={saving} onClick={() => setConfirmReset(true)}>{t("重置为默认网络")}</Button>
    </div>}
    <ConfirmDialog open={confirmReset} title={t("重置为默认网络")} busy={saving} confirmLabel={t("确认")} onCancel={() => setConfirmReset(false)} onConfirm={() => { setConfirmReset(false); onReset(); }}>
      <p>{t("将替换损坏的代理配置并清除原代理凭据，其他设置不变。")}</p>
    </ConfirmDialog>
    {editing ? <>
      <div className={row.row}>
        <strong>{t("代理方式")}</strong>
        <div className={row.control}><Select ariaLabel={t("代理方式")} value={draft.mode} disabled={saving} options={[{ value: "default", label: t("默认") }, { value: "custom", label: t("自定义") }]} onChange={(mode) => onDraftChange({ ...draft, mode: mode as ProxySettingsInput["mode"] })} /></div>
      </div>
      {custom && <>
        <div className={row.row}>
          <strong>{t("代理地址")}</strong>
          <div className={row.control}><TextInput aria-label={t("代理地址")} disabled={saving} value={draft.address} placeholder="http://127.0.0.1:7890" onChange={(event) => onDraftChange({ ...draft, address: event.target.value })} /></div>
        </div>
        <div className={[row.row, row.auto].join(" ")}>
          <strong>{t("认证")}</strong>
          <Checkbox checked={draft.auth_enabled} disabled={saving} label={t("代理需要认证")} onChange={(auth_enabled) => onDraftChange({ ...draft, auth_enabled })} />
        </div>
        {draft.auth_enabled && <>
          <div className={row.row}>
            <strong>{t("用户名")}</strong>
            <div className={row.control}><TextInput aria-label={t("用户名")} disabled={saving} value={draft.username} autoComplete="off" onChange={(event) => onDraftChange({ ...draft, username: event.target.value })} /></div>
          </div>
          <div className={row.row}>
            <strong>{t("密码")}</strong>
            <div className={row.control}><TextInput aria-label={t("密码")} disabled={saving} type="password" value={draft.password ?? ""} autoComplete="new-password" placeholder={settings?.has_password ? t("留空表示保留当前密码") : ""} onChange={(event) => onDraftChange({ ...draft, password: event.target.value })} /></div>
          </div>
        </>}
      </>}
    </> : <>
      <div className={row.row}><strong>{t("代理方式")}</strong><span className={row.value}>{settings ? modeLabel(settings.mode) : t("加载中…")}</span></div>
      {settings?.mode === "custom" && <>
        <div className={row.row}><strong>{t("代理地址")}</strong><span className={row.value}>{settings.address}</span></div>
        <div className={row.row}><strong>{t("认证")}</strong><span className={row.value}>{settings.auth_enabled ? t("已启用") : t("未启用")}</span></div>
        {settings.auth_enabled && <>
          <div className={row.row}><strong>{t("用户名")}</strong><span className={row.value}>{settings.username || "—"}</span></div>
          <div className={row.row}><strong>{t("密码")}</strong><span className={row.value}>{settings.has_password ? t("已设置") : t("未设置")}</span></div>
        </>}
      </>}
    </>}
  </TitledCard>;
}
