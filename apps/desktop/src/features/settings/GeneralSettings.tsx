import { Select } from "../../shared/ui/Select";
import { SegmentedControl } from "../../shared/ui/SegmentedControl";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import { appStore, useAppStore } from "../../shared/store/appStore";
import { setLocalePreference, useI18n, type LocalePreference } from "../../i18n/store";
import { themeOptions } from "../../shared/theme/theme";
import row from "../../shared/ui/CardRow.module.scss";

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
    <div className={row.row}>
      <div className={row.details}>
        <strong>{t("语言")}</strong>
        <small className={row.hint}>{t("不支持的系统语言使用英文。")}</small>
      </div>
      <div className={row.control}>
        <Select
          value={preference}
          ariaLabel={t("语言")}
          options={[
            { value: "system", label: t("跟随系统") },
            { value: "zh-CN", label: "简体中文" },
            { value: "en-US", label: "English" },
          ]}
          onChange={(value) => void changeLocale(value as LocalePreference)}
        />
      </div>
    </div>
    <div className={[row.row, row.auto].join(" ")}>
      <strong>{t("主题")}</strong>
      <SegmentedControl
        label={t("主题")}
        value={theme}
        options={themeOptions.map(({ id }) => ({ value: id, label: id === "default-dark" ? t("暗色") : t("亮色") }))}
        onChange={(id) => appStore.selectTheme(id)}
      />
    </div>
  </TitledCard>;
}
