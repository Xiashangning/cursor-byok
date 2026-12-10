import { useEffect, useRef, useState } from "react";
import type { ImageGenerationSettings, ImageGenerationSettingsInput } from "../../shared/api";
import { api } from "../../shared/api";
import { Button } from "../../shared/ui/Button";
import row from "../../shared/ui/CardRow.module.scss";
import controls from "../../shared/ui/Controls.module.scss";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import { Modal } from "../../shared/ui/Modal";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import styles from "./ImageGenerationSettingsCard.module.scss";

const emptyDraft: ImageGenerationSettingsInput = { base_url: "", model: "", api_key: "" };

export function ImageGenerationSettingsCard() {
  const message = useMessage();
  const [settings, setSettings] = useState<ImageGenerationSettings | null>(null);
  const [draft, setDraft] = useState<ImageGenerationSettingsInput>(emptyDraft);
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const [saveError, setSaveError] = useState<string>();

  const [loadAttempt, setLoadAttempt] = useState(0);
  const savedRevision = useRef(0);
  useEffect(() => {
    const revision = savedRevision.current;
    let active = true;
    const isCurrent = () => active && revision === savedRevision.current;
    void api.imageGenerationSettings()
      .then((value) => {
        if (!isCurrent()) return;
        setSettings(value);
        setError(undefined);
      })
      .catch((cause) => {
        if (isCurrent()) setError(errorText(cause));
      });
    return () => { active = false; };
  }, [loadAttempt]);

  const retry = () => {
    setError(undefined);
    setLoadAttempt(attempt => attempt + 1);
  };
  const edit = () => {
    if (settings === null) return;
    setDraft(settings);
    setSaveError(undefined);
    setOpen(true);
  };
  const close = () => {
    if (!saving) setOpen(false);
  };
  const save = async () => {
    if (settings === null || saving) return;
    setSaving(true);
    setSaveError(undefined);
    try {
      const saved = await api.setImageGenerationSettings({
        base_url: draft.base_url.trim(),
        model: draft.model.trim(),
        api_key: draft.api_key.trim(),
      });
      savedRevision.current += 1;
      setSettings(saved);
      setError(undefined);
      setOpen(false);
      message(t("图像生成设置已保存"));
    } catch (cause) {
      setSaveError(errorText(cause));
    } finally {
      setSaving(false);
    }
  };
  const configured = Boolean(settings?.base_url && settings.model && settings.api_key);

  return <>
    <TitledCard
      title={t("图像生成")}
      action={<button type="button" className={controls.textButton} disabled={settings === null} onClick={edit}>{t("编辑")}</button>}
    >
      <div className={[row.row, row.auto].join(" ")}>
        {error ? <>
          <p className={row.error} role="alert">{error}</p>
          <button type="button" className={controls.textButton} onClick={retry}>{t("重试")}</button>
        </> : <>
          <strong>{t("状态")}</strong>
          <span className={row.value}>{settings === null ? t("加载中…") : configured ? t("已配置") : t("未配置")}</span>
        </>}
      </div>
      {configured && <div className={row.row}><strong>{t("模型")}</strong><span className={row.value}>{settings?.model}</span></div>}
    </TitledCard>
    <Modal open={open} title={t("图像生成")} compact busy={saving} onClose={close} onSubmit={() => void save()} submitLabel={t("保存")}>
      <div className={styles.editor}>
        {saveError && <p className={row.error} role="alert">{saveError}</p>}
        <FormField label={t("服务器地址")} hint={t("使用 OpenAI 图像生成协议，系统会追加 /v1/images/generations。")}>
          <TextInput aria-label={t("服务器地址")} value={draft.base_url} placeholder="http://127.0.0.1:9000" disabled={saving} onChange={(event) => setDraft({ ...draft, base_url: event.target.value })} />
        </FormField>
        <FormField label={t("模型名称")}>
          <TextInput aria-label={t("模型名称")} value={draft.model} placeholder="gpt-image-1" disabled={saving} onChange={(event) => setDraft({ ...draft, model: event.target.value })} />
        </FormField>
        <FormField label="API Key" hint={settings?.api_key ? t("占位符表示已保存；输入新值即可替换。") : t("访问图像生成服务所需的密钥。")}>
          <SecretTextInput aria-label="API Key" value={draft.api_key} placeholder="sk-xxxxxx" autoComplete="off" disabled={saving} onChange={(event) => setDraft({ ...draft, api_key: event.target.value })} />
        </FormField>
        <Button className={styles.clearButton} variant="secondary" disabled={saving} onClick={() => setDraft(emptyDraft)}>{t("清除配置")}</Button>
      </div>
    </Modal>
  </>;
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}
