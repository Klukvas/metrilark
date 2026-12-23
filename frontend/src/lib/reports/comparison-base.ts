import type { SeriesPoint } from "@/lib/reports/chart-geometry";

/**
 * The previous period is a base for comparison only if it had something to
 * compare with: a value above zero. A series of zeros or of reasons («нет
 * данных») would draw a flat dashed line and a column of zeros that contradict
 * the cards' «Нет базы для сравнения».
 */
/** The one sentence for «the previous period gives nothing to compare with», for a real zero and for no data alike. */
export const NO_COMPARISON_BASE_NOTE = "В прошлом периоде нет данных для сравнения.";

/** The one sentence for «the comparison could not be computed»: a failed block is not an empty one. */
export const COMPARISON_FAILED_NOTE = "Сравнение с прошлым периодом недоступно.";

/** The report lists the comparison block among its errors: the previous period is unknown, not empty. */
export function comparisonFailed(report: { readonly errors?: readonly { readonly block?: string | null }[] }): boolean {
  return (report.errors ?? []).some((error) => error.block === "comparison");
}

/** Every metric says the previous period had no base (and none is only missing for a stated reason): the cards then show no comparison line, the chart one note. */
export function metricsHaveNoBase(metrics: readonly { readonly change?: number | null; readonly change_reason?: string; readonly previous_reason?: string }[]): boolean {
  return metrics.length > 0 && metrics.every((metric) => (metric.change === null || metric.change === undefined) && metric.change_reason === "no_baseline" && metric.previous_reason === undefined);
}

export function hasComparisonBase(points: readonly SeriesPoint[]): boolean {
  return !points.every(isMissingBase);
}

/** A zero, or no value with no reason given: nothing to compare with. A value missing for a stated reason is a gap, which the table explains. */
const isMissingBase = (point: SeriesPoint): boolean =>
  point.previous === 0 || ((point.previous === null || point.previous === undefined) && point.previous_reason === undefined);
