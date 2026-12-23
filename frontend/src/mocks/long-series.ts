import type { Report } from "@/lib/reports/types";

/**
 * `mlk_report_data=long-series`: the reference pageviews-by-day series
 * stretched over the requested dates, so a 31, 90 or 365 day period draws as many
 * points as the real API returns (the plain mock answers seven for any period).
 * The previous period is 80 % of each day, so the comparison has a base.
 */

const DAY_MS = 24 * 3_600_000;

type Series = NonNullable<Report["data"]["timeseries"]>;

export function longSeries(report: Report, from: string, to: string): Report {
  const series = report.data.timeseries;
  const first = series?.points[0];
  if (series === undefined || first === undefined) return report;
  const days = Math.max(1, Math.round((Date.parse(`${to}T00:00:00Z`) - Date.parse(`${from}T00:00:00Z`)) / DAY_MS) + 1);
  // The fixture's first point starts at local midnight of its own first day; keep that offset.
  const offset = Date.parse(first.start) - Date.parse(`${report.period.from}T00:00:00Z`);
  const points: Series["points"] = Array.from({ length: days }, (_, index) => {
    const source = series.points[index % series.points.length] ?? first;
    const start = Date.parse(`${from}T00:00:00Z`) + offset + index * DAY_MS;
    const value = source.value === null ? null : source.value + (index % 5) * 7;
    return { ...source, start: new Date(start).toISOString(), end: new Date(start + DAY_MS).toISOString(), value, previous: value === null ? null : Math.round(value * 0.8), incomplete: false };
  });
  return { ...report, period: { ...report.period, from, to }, data: { ...report.data, timeseries: { ...series, points } }, data_gaps: [] };
}
