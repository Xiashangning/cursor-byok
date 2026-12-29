import { useEffect, useRef, useState } from "react";
import { api, type TabSettings } from "../../shared/api";
import { Modal } from "../../shared/ui/Modal";
import row from "../../shared/ui/CardRow.module.scss";
import { useMessage } from "../../shared/ui/message";
import { CursorTabSettingsCard } from "./CursorTabSettingsCard";
import { CursorCleanupCard } from "./CursorCleanupCard";
import styles from "./CursorSettingsPanel.module.scss";

/** Cursor-specific settings: TAB upstream, then Cursor data cleanup. */
export function CursorSettingsPanel({ open, onClose }: { open: boolean; onClose: () => void }) {
  const message = useMessage();
  const [settings, setSettings] = useState<TabSettings | null>(null);
  const [draft, setDraft] = useState<TabSettings>({ mode: "direct", address: "" });
  const [editing, setEditing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const dirty = useRef(false);
  const savedRevision = useRef(0);

  useEffect(() => {
    if (!open) return;
    let active = true;
    const revision = savedRevision.current;
    const isCurrent = () => active && revision === savedRevision.current;
    setError(undefined);
    void api.tabSettings()
      .then((value) => {
        if (!isCurrent()) return;
        setSettings(value);
        if (!dirty.current) setDraft(value);
      })
      .catch((cause) => {
        if (isCurrent()) setError(errorText(cause));
      });
    return () => { active = false; };
  }, [open]);

  const cancel = () => {
    dirty.current = false;
    if (settings) setDraft(settings);
    setEditing(false);
  };
  const save = async () => {
    if (saving) return;
    setSaving(true);
    try {
      if (draft.mode === "custom" && !draft.address.trim()) throw new Error(t("TAB 服务地址不能为空"));
      const saved = await api.setTabSettings({ ...draft, address: draft.address.trim() });
      savedRevision.current++;
      setSettings(saved);
      dirty.current = false;
      setDraft(saved);
      setEditing(false);
      setError(undefined);
      message(t("TAB 设置已保存"));
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setSaving(false);
    }
  };

  return <Modal open={open} title={t("Cursor 设置")} wide bodyScrollable={false} onClose={onClose} closeLabel={t("关闭")}>
    <div className={styles.panel}>
      {error && <p className={row.error} role="alert">{error}</p>}
      <CursorTabSettingsCard
        settings={settings}
        draft={draft}
        editing={editing}
        saving={saving}
        onDraftChange={(next) => { dirty.current = true; setDraft(next); }}
        onEdit={() => { dirty.current = false; if (settings) setDraft(settings); setEditing(true); }}
        onCancel={cancel}
        onSave={() => void save()}
      />
      <CursorCleanupCard />
    </div>
  </Modal>;
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}
