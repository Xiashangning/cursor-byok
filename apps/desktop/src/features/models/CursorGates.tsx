import { createContext, useContext, type ReactNode } from "react";
import { useAppStore } from "../../shared/store/appStore";
import { CursorRecovery } from "./CursorRecovery";
import controls from "../../shared/ui/Controls.module.scss";
import { EmptyState } from "../../shared/ui/EmptyState";
import styles from "./CursorSettings.module.scss";

const CaReady = createContext(false);
const ModelsReady = createContext(false);

export function CursorCaProvider({ children }: { children: ReactNode }) {
  const { cursorHarness } = useAppStore();
  return <CaReady.Provider value={cursorHarness?.ca === "ready"}><CursorRecovery />{children}</CaReady.Provider>;
}

export function CursorCaGate({ busy, waitingForRefresh, onInitialize, onRefresh, children }: { busy: boolean; waitingForRefresh: boolean; onInitialize: () => void; onRefresh: () => void; children: ReactNode }) {
  const ready = useContext(CaReady);
  const { cursorHarness } = useAppStore();
  if (ready) return children;
  if (cursorHarness?.ca === "invalid") return null;
  if (cursorHarness?.ca === "error") return <EmptyState title={t("无法检查本地 CA 状态")} alert>
    {t("检查失败不代表 CA 已损坏，请重试。")}
    <span className={styles.gateAction}>
      <button className={controls.primary} disabled={busy} onClick={onRefresh}>{busy ? t("刷新中…") : t("重试状态检查")}</button>
    </span>
  </EmptyState>;
  const installedLocally = cursorHarness?.ca === "untrusted";
  return <EmptyState title={installedLocally ? t("需要在系统中信任本地 CA") : t("需要先初始化本地 CA")}>
    {installedLocally ? t("请在终端粘贴授权命令并输入密码，完成后点击下方按钮。") : t("CA 仅保存在本机，用于解析 Cursor 的 HTTPS 请求。")}
    <span className={styles.gateAction}>
      <button className={controls.primary} disabled={busy} onClick={waitingForRefresh ? onRefresh : onInitialize}>{busy ? t("刷新中…") : waitingForRefresh ? t("我已初始化，刷新") : installedLocally ? t("打开终端安装 CA") : t("初始化 CA")}</button>
    </span>
  </EmptyState>;
}

export function CursorModelProvider({ children }: { children: ReactNode }) {
  const { models, plugins } = useAppStore();
  const hasConfiguredPlugin = plugins.some((plugin) => plugin.providers.some((provider) => provider.configured));
  return <ModelsReady.Provider value={models.length > 0 || hasConfiguredPlugin}>{children}</ModelsReady.Provider>;
}

export function CursorModelGate({ busy, onAdd, children }: { busy: boolean; onAdd: () => void; children: ReactNode }) {
  const ready = useContext(ModelsReady);
  if (ready) return children;
  return <EmptyState title={t("还没有可供 Cursor 使用的模型")}>
    {t("添加模型后即可使用 BYOK 模型。")}
    <span className={styles.gateAction}>
      <button className={controls.primary} disabled={busy} onClick={onAdd}>{t("添加模型")}</button>
    </span>
  </EmptyState>;
}
