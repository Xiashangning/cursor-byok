import { useEffect, useState } from "react";
import { api, type AppApiSettings } from "../../shared/api";
import { Button } from "../../shared/ui/Button";
import controls from "../../shared/ui/Controls.module.scss";
import { Switch } from "../../shared/ui/Switch";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import styles from "./AppApiSettingsCard.module.scss";

export function AppApiSettingsCard({ servicePort }: { servicePort: number }) {
  const message = useMessage();
  const [saved, setSaved] = useState<AppApiSettings | null>(null);
  const [enabled, setEnabled] = useState(false);
  const [editing, setEditing] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    void api.appApiSettings().then((settings) => {
      setSaved(settings);
      setEnabled(settings.enabled);
    }).catch((cause: unknown) => message(cause instanceof Error ? cause.message : String(cause)));
  }, [message]);

  const cancel = () => {
    setEnabled(saved?.enabled ?? false);
    setEditing(false);
  };

  const save = async () => {
    try {
      setSaving(true);
      const settings = await api.setAppApiSettings({ enabled });
      setSaved(settings);
      setEnabled(settings.enabled);
      setEditing(false);
      message(t("应用控制 API 设置已保存"));
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(false);
    }
  };

  const address = `http://127.0.0.1:${servicePort}/byok/app/v1`;
  // 关闭状态不展示基础地址与备注文字:编辑时看草稿开关,否则看已保存状态。
  const active = editing ? enabled : saved?.enabled ?? false;
  const action = editing ? (
    <div className={controls.actionGroup}>
      <Button size="small" disabled={saving} onClick={cancel}>{t("取消")}</Button>
      <Button variant="primary" size="small" disabled={saving} onClick={() => void save()}>{saving ? t("保存中…") : t("保存")}</Button>
    </div>
  ) : (
    <button type="button" className={controls.textButton} disabled={!saved} onClick={() => setEditing(true)}>{t("编辑")}</button>
  );

  return <TitledCard title={t("应用控制")} action={action}>
    <div className={styles.content}>
      {editing ? <div className={styles.row}>
        <div className={styles.description}>
          <strong>{t("开启应用控制 API")}</strong>
          <small>{t("允许本机应用配置模型并调用管理接口。")}</small>
        </div>
        <Switch label={t("开启应用控制 API")} checked={enabled} disabled={saving} onChange={setEnabled} />
      </div> : <div className={styles.row}>
        <strong>{t("状态")}</strong>
        <span className={styles.value}>{saved ? (saved.enabled ? t("已启用") : t("未启用")) : t("加载中…")}</span>
      </div>}
      {active && <>
        {servicePort > 0 ? <div className={styles.row}>
          <strong>{t("基础地址")}</strong>
          <code className={styles.value}>{address}</code>
        </div> : <p className={styles.hint}>{t("服务端口由 CURSOR_LISTEN_ADDR 动态分配。")}</p>}
      </>}
    </div>
  </TitledCard>;
}
