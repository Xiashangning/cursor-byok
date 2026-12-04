import ReactDOM from "react-dom/client";
import "../node_modules/monaco-editor/min/vs/editor/editor.main.css";
import { I18nRoot } from "./i18n/I18nRoot";
import { initializeI18n, loadLocalePreference } from "./i18n/store";
import { consumeAccessTokenParam } from "./shared/api";
import { appStore } from "./shared/store/appStore";
import { applyTheme } from "./shared/theme/theme";
import "./styles/globals.scss";

consumeAccessTokenParam();
initializeI18n();
applyTheme(appStore.getSnapshot().theme);
void appStore.loadTheme();
void loadLocalePreference();
void appStore.refresh();

ReactDOM.createRoot(document.getElementById("root")!).render(
  <I18nRoot />,
);
