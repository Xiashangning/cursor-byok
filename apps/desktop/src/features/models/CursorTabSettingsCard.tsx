import type { TabMode, TabSettings } from "../../shared/api";
import { Button } from "../../shared/ui/Button";
import row from "../../shared/ui/CardRow.module.scss";
import controls from "../../shared/ui/Controls.module.scss";
import { TextInput } from "../../shared/ui/FormControls";
import { Select } from "../../shared/ui/Select";
import { TitledCard } from "../../shared/ui/TitledCard";
export function CursorTabSettingsCard({
  settings,
  draft,
  editing,
  saving,
  onDraftChange,
  onEdit,
  onCancel,
  onSave,
}: {
  settings: TabSettings | null;
  draft: TabSettings;
  editing: boolean;
  saving: boolean;
  onDraftChange: (settings: TabSettings) => void;
  onEdit: () => void;
  onCancel: () => void;
  onSave: () => void;
}) {
  const modeLabel = (mode: TabMode) => {
    if (mode === "direct") return t("直连");
    return t("自定义");
  };
  const action = editing ? (
    <div className={controls.actionGroup}>
      <Button size="small" disabled={saving} onClick={onCancel}>{t("取消")}</Button>
      <Button variant="primary" size="small" disabled={saving} onClick={onSave}>{saving ? t("保存中…") : t("保存")}</Button>
    </div>
  ) : (
    <button type="button" className={controls.textButton} disabled={!settings} onClick={onEdit}>{t("编辑")}</button>
  );

  return <TitledCard title={t("TAB 补全")} action={action}>
    {editing ? <>
      <div className={row.row}>
        <strong>{t("连接方式")}</strong>
        <div className={row.control}><Select
          value={draft.mode}
          ariaLabel={t("连接方式")}
          disabled={saving}
          options={[
            { value: "direct", label: t("直连") },
            { value: "custom", label: t("自定义") },
          ]}
          onChange={(mode) => onDraftChange({ ...draft, mode: mode as TabMode })}
        /></div>
      </div>
      {draft.mode === "custom" && <div className={row.row}>
        <div className={row.details}>
          <strong>{t("TAB 服务地址")}</strong>
          <small className={row.hint}>{t("原接口路径会追加到此服务地址。")}</small>
        </div>
        <div className={row.control}><TextInput
          value={draft.address}
          placeholder="https://tab.example.com"
          aria-label={t("TAB 服务地址")}
          disabled={saving}
          onChange={(event) => onDraftChange({ ...draft, address: event.target.value })}
          onKeyDown={(event) => { if (event.key === "Enter" && !saving) onSave(); }}
        /></div>
      </div>}
    </> : <>
      <div className={row.row}>
        <strong>{t("连接方式")}</strong>
        <span className={row.value}>{settings ? modeLabel(settings.mode) : t("加载中…")}</span>
      </div>
      {settings?.mode === "custom" && <div className={row.row}>
        <strong>{t("TAB 服务地址")}</strong>
        <span className={row.value}>{settings.address}</span>
      </div>}
    </>}
  </TitledCard>;
}
