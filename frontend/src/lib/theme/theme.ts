/**
 * Dashboard theme preference (plan: «Тема хранится как настройка кабинета»).
 *
 * Kept in a host-only cookie so the server renders the right class on <html>
 * and no inline script runs before hydration (1-07 council, Q6). The cookie
 * holds one of three words and nothing else; it is not a visitor identifier.
 */

export const THEMES = ["system", "light", "dark"] as const;
export type Theme = (typeof THEMES)[number];

export const THEME_COOKIE = "__Host-mlk_theme";
const ONE_YEAR_SECONDS = 365 * 24 * 60 * 60;

/** Anything but an exact known value means "follow the system". */
export function parseTheme(value: string | undefined): Theme {
  return THEMES.find((theme) => theme === value) ?? "system";
}

/** Class for <html>: none for "system", so `prefers-color-scheme` decides. */
export function themeClass(theme: Theme): string | undefined {
  return theme === "system" ? undefined : theme;
}

export function themeCookie(theme: Theme): string {
  if (theme === "system") {
    return `${THEME_COOKIE}=; Path=/; Secure; SameSite=Lax; Max-Age=0`;
  }
  return `${THEME_COOKIE}=${theme}; Path=/; Secure; SameSite=Lax; Max-Age=${ONE_YEAR_SECONDS}`;
}
