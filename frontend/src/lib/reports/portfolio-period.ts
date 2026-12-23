import { resolvePeriod, shiftDate, todayIn, type DateRange } from "@/lib/url/period";
import type { Period } from "@/lib/url/report-state";

/**
 * Portfolio presets across timezones (card 4-02, «Пресеты портфеля между
 * timezone»; 4-12 Q-5). A preset is counted on the browser's calendar, so the
 * whole portfolio is one request for one pair of dates; the API then reads
 * those dates in every project's own timezone. Chosen dates are sent as they are.
 */

/** What a browser without a resolvable zone counts in: a valid IANA name, never empty. */
export const FALLBACK_TIMEZONE = "Etc/UTC";

/** Where a project's day stands against the requested dates, on its own clock. */
export type ProjectDayState = "not_started" | "in_progress" | "closed";

/**
 * The browser's IANA zone. Client-only: the server has no browser, so a
 * caller resolves it after hydration (see `useBrowserTimezone`).
 */
export function browserTimezone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || FALLBACK_TIMEZONE;
  } catch {
    // An Intl without time zone data still lets the portfolio ask for UTC dates.
    return FALLBACK_TIMEZONE;
  }
}

/** The dates the portfolio asks for: a preset on the browser's calendar, chosen dates as they are. */
export function portfolioRange(period: Period, browserTimeZone: string, now: Date): DateRange {
  return resolvePeriod(period, browserTimeZone, now);
}

/**
 * `not_started`: the project's today is before `from`, its actual interval is
 * empty. `in_progress`: its today is within the dates (`to` may lie ahead,
 * metrics.md «Правила периода»). `closed`: its today is past `to`.
 */
export function projectDayState(projectTimeZone: string, range: DateRange, now: Date): ProjectDayState {
  const today = todayIn(projectTimeZone, now);
  // ISO dates compare as strings.
  if (today < range.from) return "not_started";
  return today <= range.to ? "in_progress" : "closed";
}

/** The one day before `from`: where a preset goes when the API says it has not started anywhere yet. */
export function previousDay(range: DateRange): DateRange {
  const day = shiftDate(range.from, -1);
  return { from: day, to: day };
}
