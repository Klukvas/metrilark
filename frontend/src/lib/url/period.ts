import { PRESET_DAYS, type Period } from "@/lib/url/report-state";

/**
 * Turns the URL period into the inclusive `from`/`to` dates the query API
 * takes. Presets are counted back from "today" in the report timezone, so
 * the same URL shows the same days to everyone looking at that project.
 */

export interface DateRange {
  readonly from: string;
  readonly to: string;
}

const MS_PER_DAY = 86_400_000;

/** `YYYY-MM-DD` of `now` as seen in `timeZone`. */
export function todayIn(timeZone: string, now: Date): string {
  // en-CA formats dates as YYYY-MM-DD.
  return new Intl.DateTimeFormat("en-CA", { timeZone, year: "numeric", month: "2-digit", day: "2-digit" }).format(now);
}

export function shiftDate(isoDate: string, days: number): string {
  const [year, month, day] = isoDate.split("-").map(Number);
  const shifted = new Date(Date.UTC(year ?? 1970, (month ?? 1) - 1, day ?? 1) + days * MS_PER_DAY);
  return shifted.toISOString().slice(0, 10);
}

/** The dates of a period when `today` is the current day of the report timezone. */
export function resolvePeriodOn(period: Period, today: string): DateRange {
  if (period.kind === "custom") {
    return { from: period.from, to: period.to };
  }
  return { from: shiftDate(today, -(PRESET_DAYS[period.preset] - 1)), to: today };
}

export function resolvePeriod(period: Period, timeZone: string, now: Date): DateRange {
  return resolvePeriodOn(period, todayIn(timeZone, now));
}
