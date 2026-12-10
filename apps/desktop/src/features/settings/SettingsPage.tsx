import type { ReactNode } from "react";
import { PageContent } from "../../shell/layout/PageContent";
import row from "../../shared/ui/CardRow.module.scss";
import { Switch } from "../../shared/ui/Switch";
import { TitledCard } from "../../shared/ui/TitledCard";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { AppLifecycleSettingsCard } from "./AppLifecycleSettingsCard";
import { CommitSettingsCard } from "./CommitSettingsCard";
import { GeneralSettings } from "./GeneralSettings";
import { ImageGenerationSettingsCard } from "./ImageGenerationSettingsCard";
import { NetworkSettings } from "./NetworkSettings";
import { StorageSettingsCard } from "./StorageSettingsCard";
import styles from "./SettingsPage.module.scss";

function SettingsGroup({ id, title, children }: { id: string; title: string; children: ReactNode }) {
  return <section className={styles.group} aria-labelledby={id}>
    <h2 className={styles.groupTitle} id={id}>{title}</h2>
    {children}
  </section>;
}

export function SettingsPage() {
  const { detailed } = useAppStore();
  const sections = [
    {
      key: "general",
      estimatedHeight: 440,
      content: <SettingsGroup id="settings-general" title={t("通用")}>
        <GeneralSettings />
        <AppLifecycleSettingsCard />
      </SettingsGroup>,
    },
    {
      key: "network",
      estimatedHeight: 880,
      content: <SettingsGroup id="settings-network" title={t("网络")}>
        <NetworkSettings />
      </SettingsGroup>,
    },
    {
      key: "models",
      estimatedHeight: 420,
      content: <SettingsGroup id="settings-models" title={t("模型功能")}>
        <CommitSettingsCard />
        <ImageGenerationSettingsCard />
      </SettingsGroup>,
    },
    {
      key: "storage",
      estimatedHeight: 660,
      content: <SettingsGroup id="settings-storage" title={t("存储管理")}>
        <TitledCard title={t("调用记录")}>
          <div className={[row.row, row.auto].join(" ")}>
            <div className={row.details}>
              <strong>{t("详细模式")}</strong>
              <small className={row.hint}>{detailed ? t("当前保存完整请求和响应流。") : t("当前只记录时间、状态与用量。")}</small>
            </div>
            <Switch
              checked={detailed}
              label={t("详细模式")}
              onChange={(checked) => void appStore.updateDetailed(checked)}
            />
          </div>
        </TitledCard>
        <StorageSettingsCard />
      </SettingsGroup>,
    },
  ];
  return <PageContent title={t("设置")} sections={sections} />;
}