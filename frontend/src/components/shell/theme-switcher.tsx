"use client";

import { useId, useState } from "react";

import { themeClass, themeCookie, THEMES, type Theme } from "@/lib/theme/theme";

const LABELS: Readonly<Record<Theme, string>> = {
  system: "Как в системе",
  light: "Светлая",
  dark: "Тёмная",
};

/** Applies the theme at once and remembers it in the theme cookie. */
export function ThemeSwitcher({ initial }: { readonly initial: Theme }) {
  const id = useId();
  const [theme, setTheme] = useState<Theme>(initial);

  const apply = (next: Theme) => {
    setTheme(next);
    const root = document.documentElement;
    root.classList.remove("light", "dark");
    const className = themeClass(next);
    if (className !== undefined) {
      root.classList.add(className);
    }
    document.cookie = themeCookie(next);
  };

  return (
    <div className="flex flex-col gap-1">
      <label htmlFor={id} className="text-xs text-text-secondary">
        Тема
      </label>
      <select
        id={id}
        value={theme}
        onChange={(event) => apply(THEMES.find((item) => item === event.target.value) ?? "system")}
        className="rounded-control border border-control-border bg-surface px-2 py-1.5 text-sm"
      >
        {THEMES.map((item) => (
          <option key={item} value={item}>
            {LABELS[item]}
          </option>
        ))}
      </select>
    </div>
  );
}
