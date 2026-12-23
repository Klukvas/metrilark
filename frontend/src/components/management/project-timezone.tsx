"use client";

import { useEffect, useId, useState } from "react";

import { Field } from "@/components/management/ui";

/** Older browsers still report the retired names; the server stores the canonical one, so the form offers it from the start. */
const RENAMED_TIMEZONES: Readonly<Record<string, string>> = { "Europe/Kiev": "Europe/Kyiv", "Asia/Calcutta": "Asia/Kolkata", "Asia/Saigon": "Asia/Ho_Chi_Minh" };
export const canonicalTimezone = (name: string): string => RENAMED_TIMEZONES[name] ?? name;

function browserTimezones() {
  let timezone = "Etc/UTC";
  let suggestions: readonly string[] = [];
  try {
    timezone = canonicalTimezone(Intl.DateTimeFormat().resolvedOptions().timeZone || timezone);
  } catch {
    // Keep a valid editable default when the browser cannot resolve its zone.
  }
  try {
    if (typeof Intl.supportedValuesOf === "function") suggestions = Intl.supportedValuesOf("timeZone");
  } catch {
    // Manual IANA input remains available without the optional suggestions API.
  }
  return { timezone, suggestions };
}

/** The browser's own zone and the IANA names it knows, resolved after hydration so SSR and the first render stay identical. */
export function useBrowserTimezones(): { readonly timezone: string; readonly suggestions: readonly string[] } {
  const [browser, setBrowser] = useState({ timezone: "", suggestions: [] as readonly string[] });
  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setBrowser(browserTimezones());
  }, []);
  return browser;
}

export function ProjectTimezone({ error }: { readonly error?: string | undefined }) {
  const listId = useId();
  const browser = useBrowserTimezones();
  return <>
    <Field label="Часовой пояс" name="timezone" defaultValue={browser.timezone} list={listId} placeholder="Определяем часовой пояс…" autoComplete="off" required error={error} />
    <datalist id={listId}>{browser.suggestions.map((timezone) => <option key={timezone} value={timezone} />)}</datalist>
  </>;
}
