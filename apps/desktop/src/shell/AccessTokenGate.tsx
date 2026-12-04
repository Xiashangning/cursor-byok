import { useState, type FormEvent } from "react";
import { createPortal } from "react-dom";
import { useAppStore } from "../shared/store/appStore";
import { Button } from "../shared/ui/Button";
import { Card } from "../shared/ui/Card";
import { TextInput } from "../shared/ui/FormControls";
import styles from "./AccessTokenGate.module.scss";

export function AccessTokenGate() {
  const { accessTokenRequired } = useAppStore();
  const [token, setToken] = useState("");
  if (!accessTokenRequired) return null;
  const connect = (event: FormEvent) => {
    event.preventDefault();
    const value = token.trim();
    if (!value) return;
    // Reload through the same one-shot URL bootstrap so every request is
    // retried with the token; the credential itself never touches storage.
    const url = new URL(window.location.href);
    url.searchParams.set("token", value);
    window.location.replace(url);
  };
  return createPortal(
    <div className={styles.mask}>
      <Card className={styles.card}>
        <form className={styles.form} onSubmit={connect}>
          <strong>{t("需要访问令牌")}</strong>
          <small>{t("令牌可在部署日志或已登录设备的设置中找到。")}</small>
          <TextInput
            type="password"
            value={token}
            autoFocus
            autoComplete="off"
            placeholder={t("访问令牌")}
            aria-label={t("访问令牌")}
            onChange={(event) => setToken(event.target.value)}
          />
          <Button variant="primary" type="submit" disabled={!token.trim()}>{t("连接")}</Button>
        </form>
      </Card>
    </div>,
    document.body,
  );
}
