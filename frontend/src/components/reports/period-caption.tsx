"use client";

import { useReportRange } from "@/lib/reports/use-report-range";
import { formatShortDayRange } from "@/lib/time/format";
import type { Period } from "@/lib/url/report-state";

/**
 * The chosen period on a phone, where the dates button may be scrolled out of
 * the bar's strip: «1–7 нояб.», read as «Период: 1–7 нояб.». Hidden from md up.
 */
export function PeriodCaption({ period, timezone, className = "" }: { readonly period: Period; readonly timezone: string | null; readonly className?: string }) {
  const range = useReportRange(period, timezone);
  if (timezone === null) return null;
  return <p data-period-caption="" className={`tabular text-sm text-text-secondary md:hidden ${className}`}>
    <span className="sr-only">Период: </span>{formatShortDayRange(range.from, range.to)}
  </p>;
}
