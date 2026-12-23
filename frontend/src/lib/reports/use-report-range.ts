"use client";

import { useProjectToday } from "@/lib/time/project-today";
import { resolvePeriodOn, type DateRange } from "@/lib/url/period";
import type { Period } from "@/lib/url/report-state";

/** The timezone a screen asks with before the project is known; its reports are held back until then. */
const UNKNOWN_PROJECT_TIMEZONE = "Etc/UTC";

/**
 * The dates the screen's period has today in the project timezone. Every screen
 * and its header read the day from the same place, so they roll together at the
 * zone's midnight and never disagree; a custom period never rolls.
 */
export function useReportRange(period: Period, timezone: string | null): DateRange {
  return resolvePeriodOn(period, useProjectToday(timezone ?? UNKNOWN_PROJECT_TIMEZONE));
}
