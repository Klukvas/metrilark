import type { components } from "@/lib/api/schema.gen";
import { formatClock } from "@/lib/time/format";

/**
 * How the realtime screen writes time (4-13 S6): minutes are UTC instants,
 * shown as ЧЧ:ММ in the project's timezone, so they match the project's
 * reports; the lag is whole minutes between the answer and its window.
 */

export type RealtimeReport = components["schemas"]["RealtimeReport"];
export type RealtimeMinute = RealtimeReport["minutes"][number];

const MINUTE_MS = 60_000;

export function minuteFormat(timezone: string): (value: string) => string {
  return (value) => formatClock(value, timezone);
}

/** No watermark yet: `window.from = window.to` and no minutes (OpenAPI). */
export const hasNoWatermark = (report: RealtimeReport): boolean => report.minutes.length === 0;

/** `generated_at − window.to` in whole minutes; the window ends at the minute of `processed_until`. */
export function lagMinutes(report: RealtimeReport): number {
  return Math.max(0, Math.floor((Date.parse(report.generated_at) - Date.parse(report.window.to)) / MINUTE_MS));
}

export const windowPageviews = (report: RealtimeReport): number =>
  report.minutes.reduce((sum, minute) => sum + (minute.pageviews ?? 0), 0);
