import { useSyncExternalStore } from "react";
import { readDesktopSettings, updateDesktopSettings } from "../shared/settings/desktopSettings";
import { setRuntimeLocale, type Locale } from "./runtime";

export type LocalePreference = "system" | Locale;

type I18nSnapshot = {
  preference: LocalePreference;
  locale: Locale;
};

const listeners = new Set<() => void>();
let initialized = false;
let snapshot: I18nSnapshot = { preference: "system", locale: "en-US" };
// A startup read must not overwrite a selection made while it was in flight.
let generation = 0;

function isLocale(value: string | null | undefined): value is Locale {
  return value === "zh-CN" || value === "en-US";
}

function isLocalePreference(value: string | null | undefined): value is LocalePreference {
  return value === "system" || isLocale(value);
}

export function resolveSystemLocale(
  languages: readonly string[] = navigator.languages.length
    ? navigator.languages
    : [navigator.language],
): Locale {
  const normalized = languages[0]?.toLowerCase() ?? "";
  if (normalized === "zh" || normalized.startsWith("zh-")) return "zh-CN";
  if (normalized === "en" || normalized.startsWith("en-")) return "en-US";
  return "en-US";
}

/** The preference injected by the desktop server from SQLite before page scripts run. */
function startupPreference(): LocalePreference {
  if (typeof document === "undefined") return "system";
  const injected = document
    .querySelector('meta[name="byok-locale"]')
    ?.getAttribute("content");
  return isLocalePreference(injected) ? injected : "system";
}

function applyPreference(preference: LocalePreference, notify: boolean) {
  const locale = preference === "system" ? resolveSystemLocale() : preference;
  const changed = snapshot.preference !== preference || snapshot.locale !== locale;
  snapshot = { preference, locale };
  setRuntimeLocale(locale);
  document.documentElement.lang = locale;
  if (notify && changed) listeners.forEach((listener) => listener());
}

export function initializeI18n() {
  if (initialized) return;
  initialized = true;
  applyPreference(startupPreference(), false);
  window.addEventListener("languagechange", () => {
    if (snapshot.preference === "system") applyPreference("system", true);
  });
}

export async function loadLocalePreference() {
  const run = ++generation;
  try {
    const settings = await readDesktopSettings();
    if (run === generation && isLocalePreference(settings.locale)) {
      applyPreference(settings.locale, true);
    }
  } catch {
    // Keep the server-injected or system preference when the API is unreachable.
  }
}

export async function setLocalePreference(preference: LocalePreference) {
  generation++;
  applyPreference(preference, true);
  await updateDesktopSettings({ locale: preference });
}

export function useI18n(): I18nSnapshot {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => snapshot,
  );
}
