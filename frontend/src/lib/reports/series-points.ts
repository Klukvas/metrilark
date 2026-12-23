import type { SeriesPoint } from "@/lib/reports/chart-geometry";
import type { Report } from "@/lib/reports/types";
import { dayOfInstant, formatShortDate, formatShortDateTime, formatShortDayRange } from "@/lib/time/format";
import type { Interval } from "@/lib/url/report-state";

/**
 * What the metric chart and its table say about one point of a series: its
 * label in the report timezone, whether a data gap of the current period
 * touches it, and whether its days were built by the previous metric
 * definitions (`legacy_metrics_v_days`).
 */

type DataGap = Report["data_gaps"][number];

const isoDay = (moment: number, timeZone: string): string => dayOfInstant(new Date(moment).toISOString(), timeZone);

/** A moment as «1 нояб., 14:30» in the report timezone, like the hourly points. */
export const momentLabel = (value: string, timeZone: string): string => formatShortDateTime(value, timeZone);

/** The last moment inside the point; `end` itself is exclusive. A zero-length point ends where it starts. */
const lastMoment = (point: SeriesPoint): number => Math.max(Date.parse(point.start), Date.parse(point.end) - 1);

/** Day for `day`, day and hour for `hour`, the clipped range for `week` and `month`. */
export function pointLabel(point: SeriesPoint, interval: Interval, timeZone: string): string {
  switch (interval) {
    case "hour":
      return momentLabel(point.start, timeZone);
    case "day":
      return formatShortDate(point.start, timeZone);
    case "week":
    case "month":
      return formatShortDayRange(isoDay(Date.parse(point.start), timeZone), isoDay(lastMoment(point), timeZone));
  }
}

/** A week or a month is labelled by its first day on the axis; the table has the whole range. */
export function axisPointLabel(point: SeriesPoint, interval: Interval, timeZone: string): string {
  return interval === "week" || interval === "month" ? formatShortDate(point.start, timeZone) : pointLabel(point, interval, timeZone);
}

/** A gap of the current period overlaps `[start, end)`; a zero-length point has no time to lose. */
export function isPointInGap(point: SeriesPoint, gaps: readonly DataGap[]): boolean {
  const start = Date.parse(point.start);
  const end = Date.parse(point.end);
  return gaps.some((gap) => gap.in_comparison !== true && Date.parse(gap.from) < end && start < Date.parse(gap.to));
}

/** Any of the point's days in the report timezone is a `legacy_metrics_v_days` day. */
export function isLegacyPoint(point: SeriesPoint, legacyDays: readonly string[], timeZone: string): boolean {
  if (legacyDays.length === 0 || Date.parse(point.end) <= Date.parse(point.start)) return false;
  const first = isoDay(Date.parse(point.start), timeZone);
  const last = isoDay(lastMoment(point), timeZone);
  return legacyDays.some((day) => first <= day && day <= last);
}
