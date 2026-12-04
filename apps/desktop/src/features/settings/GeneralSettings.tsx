import { Select } from "../../shared/ui/Select";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { setLocalePreference, useI18n, type LocalePreference } from "../../i18n/store";
import { themeOptions } from "../../shared/theme/theme";
import styles from "./GeneralSettings.module.scss";

export function GeneralSettings() {
  const { theme } = useAppStore();
  const { preference } = useI18n();
  const message = useMessage();

  const changeLocale = async (value: LocalePreference) => {
    try {
      await setLocalePreference(value);
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause));
    }
  };

  return <TitledCard title={t("界面")}>
    <div className={styles.content}>
      <div className={styles.row}>
        <div className={styles.details}>
          <strong>{t("界面语言")}</strong>
          <small>{t("不支持的系统语言使用英文。")}</small>
        </div>
        <div className={styles.control}>
          <Select
            value={preference}
            ariaLabel={t("界面语言")}
            options={[
              { value: "system", label: t("跟随系统") },
              { value: "zh-CN", label: "简体中文" },
              { value: "en-US", label: "English" },
            ]}
            onChange={(value) => void changeLocale(value as LocalePreference)}
          />
        </div>
      </div>
      <div className={styles.row}>
        <strong>{t("主题")}</strong>
        <div className={styles.themeActions} role="group" aria-label={t("主题")}>
          {themeOptions.map(({ id }) => (
            <button
              type="button"
              aria-pressed={theme === id}
              className={theme === id ? styles.selected : ""}
              key={id}
              onClick={() => appStore.selectTheme(id)}
            >
              {id === "default-dark" ? t("默认暗色") : t("默认亮色")}
            </button>
          ))}
        </div>
      </div>
    </div>
  </TitledCard>;
}