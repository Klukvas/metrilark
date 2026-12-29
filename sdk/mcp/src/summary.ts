/**
 * The one-line answer above the data. It is built from numbers, dates and
 * contract identifiers only, never from strings that visitors can write.
 */
import type { Envelope, Metric } from "./api/responses.js";

function round(value: number): string {
  return String(Math.round(value * 100) / 100);
}

function formatValue(value: number, unit: string | undefined): string {
  if (unit === "fraction") return `${round(value * 100)}%`;
  if (unit === "seconds") return `${round(value)} s`;
  return round(value);
}

function formatChange(metric: Metric): string {
  if (typeof metric.change !== "number") return "";
  const sign = metric.change > 0 ? "+" : "";
  // `absolute` is a difference of fractions, i.e. percentage points.
  const suffix = metric.change_kind === "absolute" ? " pp" : "%";
  return ` (${sign}${round(metric.change * 100)}${suffix} vs previous)`;
}

export function formatMetrics(metrics: readonly Metric[]): string {
  if (metrics.length === 0) return "no metrics";
  return metrics
    .map((metric) =>
      metric.value === null
        ? `${metric.key} n/a`
        : `${metric.key} ${formatValue(metric.value, metric.unit)}${formatChange(metric)}`,
    )
    .join(", ");
}

export function formatPeriod(report: Envelope, environment: string): string {
  const { from, to, timezone, is_current_interval_incomplete } = report.period;
  const notes = [environment, ...(timezone === undefined ? [] : [timezone])];
  if (is_current_interval_incomplete === true) notes.push("today still incomplete");
  return `${from}..${to} (${notes.join(", ")})`;
}

/** Gaps and failed blocks must not read as zero traffic. */
export function formatWarnings(report: Envelope): string {
  const warnings: string[] = [];
  if ((report.data_gaps?.length ?? 0) > 0) warnings.push("the period has data gaps");
  for (const error of report.errors ?? []) {
    warnings.push(`${error.block} unavailable (${error.code})`);
  }
  return warnings.length === 0 ? "" : ` Warning: ${warnings.join("; ")}.`;
}
