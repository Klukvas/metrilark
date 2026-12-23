import type { Metric, Report } from "@/lib/reports/types";

/**
 * «Пусто» of stage-4-screens.md: a successful 200 with zeros or an empty `items`.
 * A null value is a reason (gap, no denominator, foreign timezone), never a zero,
 * so only `no_denominator` — the null of a period without visits — counts as empty.
 */
const isEmptyMetric = (metric: Metric): boolean => metric.value === 0 || (metric.value === null && metric.reason === "no_denominator");

/**
 * Whether every block present in `data` is empty. A report with no block at all
 * (the primary block failed into `errors[]`) is not empty: that is an error, and
 * an error never looks like zero data. Goals and funnels decide for themselves.
 */
export function isEmptyReport(report: Report): boolean {
  const { metrics, timeseries, breakdown } = report.data;
  const checks = [
    metrics === undefined ? null : metrics.length === 0 || metrics.every(isEmptyMetric),
    timeseries === undefined ? null : timeseries.points.every((point) => point.value === 0),
    breakdown === undefined ? null : breakdown.rows.length === 0 && breakdown.other === null,
  ].filter((check): check is boolean => check !== null);
  return checks.length > 0 && checks.every(Boolean);
}
