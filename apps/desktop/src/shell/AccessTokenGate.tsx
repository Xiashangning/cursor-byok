import { useState, type FormEvent } from "react";
import { useAppStore } from "../shared/store/appStore";
import { TextInput } from "../shared/ui/FormControls";
import { Modal } from "../shared/ui/Modal";
import styles from "./AccessTokenGate.module.scss";

export function AccessTokenGate() {
  const { accessTokenRequired } = useAppStore();
  const [token, setToken] = useState("");
  if (!accessTokenRequired) return null;
  const connect = () => {
    const value = token.trim();
    if (!value) return;
    // Reload through the same one-shot URL bootstrap so every request is
    // retried with the token; the credential itself never touches storage.
    const url = new URL(window.location.href);
    url.searchParams.set("token", value);
    window.location.replace(url);
  };
  return <Modal
    open
    compact
    title={t("需要访问令牌")}
    submitLabel={t("连接")}
    submitDisabled={!token.trim()}
    onSubmit={connect}
  >
    <form className={styles.form} onSubmit={(event: FormEvent) => { event.preventDefault(); connect(); }}>
      <small>{t("令牌可在部署日志或已登录设备的设置中找到。")}</small>
      <TextInput
        type="password"
        value={token}
        autoComplete="off"
        placeholder={t("访问令牌")}
        aria-label={t("访问令牌")}
        onChange={(event) => setToken(event.target.value)}
      />
    </form>
  </Modal>;
}
