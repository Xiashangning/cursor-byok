export const themeIds = ["default-dark", "default-light"] as const;
export type ThemeId = (typeof themeIds)[number];

export const themeOptions = [
  { id: "default-dark" },
  { id: "default-light" },
] satisfies { id: ThemeId }[];

export function isThemeId(value: string | null | undefined): value is ThemeId {
  return value !== null && themeIds.some((id) => id === value);
}

/** The theme already applied to the document by the server-injected page bootstrap. */
export function appliedTheme(): ThemeId {
  if (typeof document === "undefined") return "default-dark";
  const theme = document.documentElement?.dataset?.theme;
  return isThemeId(theme) ? theme : "default-dark";
}

export function applyTheme(themeId: ThemeId) {
  document.documentElement.dataset.theme = themeId;
}
