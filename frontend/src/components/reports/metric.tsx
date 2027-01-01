import type { ReactNode } from "react";
import { durationLabel, NO_DURATION_LABEL } from "@/lib/reports/duration-label";
import type { Metric } from "@/lib/reports/types";

export const METRIC_LABELS: Readonly<Record<Metric["key"], string>> = {
  visitors: "Посетители", visits: "Визиты", pageviews: "Просмотры", events: "События", server_events: "Серверные события",
  views_per_visit: "Просмотры за визит", bounce_rate: "Отказы", visit_duration: "Длительность визита", time_on_page: "Время на странице", conversion_rate: "Конверсия", goal_events: "Достижения цели",
};
/** A rate or average whose denominator is under 30 (metrics.md, «Формат значений»). */
export const LOW_SAMPLE_NOTE = "Мало данных: меньше 30 в знаменателе";
const LOW_SAMPLE_DENOMINATOR = 30;
const REASONS: Readonly<Record<string, string>> = {
  data_unavailable: "Данные недоступны", no_baseline: "Нет базы для сравнения", incomplete_baseline: "Неполная база для сравнения",
  no_denominator: "Нет данных для расчёта", no_visitor_identity: "Нет идентификатора посетителя", timezone_differs_from_project: "Недоступно в другом часовом поясе",
  not_available_for_other: "Недоступно для остальных", suppressed: "Скрыто",
};
export const reasonLabel = (reason: string | undefined): string => REASONS[reason ?? ""] ?? "Данные недоступны";
const number = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 2 });
const integer = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 0 });
const decimal = new Intl.NumberFormat("ru-RU", { minimumFractionDigits: 1, maximumFractionDigits: 1 });
const exactNumber = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 8 });
/** `prefix` sits inside the value's inline block, so the «≈» never wraps away from the first part of the number. */
function PrecisionValue({ label, exact, prefix }: { readonly label: string; readonly exact: string; readonly prefix?: ReactNode }) {
  const rounded = label !== exact;
  return <span className="precise-value" role={rounded ? "group" : undefined} tabIndex={rounded ? 0 : undefined} title={rounded ? `Точно: ${exact}` : undefined} aria-label={rounded ? `${label}; точное значение: ${exact}` : undefined}>
    {prefix}{label}{rounded ? <span aria-hidden="true" className="exact-value text-xs font-normal text-text-secondary">Точно: {exact}</span> : null}
  </span>;
}
function exactValue(value: number, unit: string): string {
  return unit === "fraction" ? `${exactNumber.format(value * 100)} %` : `${exactNumber.format(value)}${unit === "seconds" ? " с" : ""}`;
}
function changeLabels(value: number, kind: Metric["change_kind"]): { label: string; exact: string } {
  const sign = value > 0 ? "+" : "";
  const unit = kind === "absolute" ? "п.п." : "%";
  return { label: `${sign}${(kind === "absolute" ? decimal : integer).format(value * 100)} ${unit}`, exact: `${sign}${exactNumber.format(value * 100)} ${unit}` };
}
export function valueLabel(value: number | null | undefined, unit = "count", reason?: string): string {
  if (value === null || value === undefined) return reasonLabel(reason);
  if (unit === "fraction") return `${decimal.format(value * 100)} %`;
  if (unit === "seconds") return durationLabel(value);
  return (unit === "count" || unit === "visitor_days" || unit === "visitors" ? integer : number).format(value);
}
/**
 * A duration runs to minutes, so it reads «2 мин 5 с»; the exact seconds show only when the label rounds them.
 * `isWrappable` (a KPI card) lets a long duration break between its parts.
 */
function valueTexts(metric: Metric, value: number, isWrappable: boolean): { label: string; exact: string } {
  if (metric.unit !== "seconds") return { label: valueLabel(value, metric.unit, metric.reason), exact: exactValue(value, metric.unit) };
  const label = isWrappable ? durationLabel(value, " ") : durationLabel(value);
  return { label, exact: Number.isInteger(value) || label === NO_DURATION_LABEL ? label : exactValue(value, metric.unit) };
}
/** No browser reported the time of this page: most often the site has the previous counter script. A dash, not a failure. */
const hasNoTimeReports = (metric: Metric): boolean => metric.key === "time_on_page" && metric.value === null && metric.reason === "no_denominator";
/**
 * The previous period has no time report at all, as for every page until the new
 * counter script has run for a whole period: the cell shows the current value
 * alone, not three lines about a comparison that cannot exist yet (ADR-0011).
 */
const lacksTimeBaseline = (metric: Metric): boolean => metric.key === "time_on_page" && metric.previous_reason === "no_denominator";
/** `low_sample` is also set by the previous denominator; without a time baseline only the current one counts. */
const showsLowSample = (metric: Metric): boolean =>
  Boolean(metric.low_sample) && (!lacksTimeBaseline(metric) || (metric.denominator ?? 0) < LOW_SAMPLE_DENOMINATOR);
const showsChange = (metric: Metric, compare: boolean): boolean =>
  compare && !lacksTimeBaseline(metric) && (metric.change !== undefined || metric.change_reason !== undefined);
const showsPreviousReason = (metric: Metric, compare: boolean): boolean =>
  compare && !lacksTimeBaseline(metric) && metric.previous === null && Boolean(metric.previous_reason);
/** `MetricValue` writes a line under the number: the change, why the previous period is missing, or a small sample. */
export const hasValueNotes = (metric: Metric | undefined, compare: boolean): boolean =>
  metric !== undefined && !hasNoTimeReports(metric) && (showsChange(metric, compare) || showsPreviousReason(metric, compare) || showsLowSample(metric));
interface MetricValueProps {
  readonly metric: Metric | undefined;
  readonly compare?: boolean;
  /** Put before the number, inside its line (the KPI card's «≈»). */
  readonly prefix?: ReactNode;
  /** A KPI card: a long duration may wrap between its parts. */
  readonly isWrappable?: boolean;
  /** Classes of the number's line when there is a number (the KPI card sets its size); a reason keeps the default. */
  readonly valueClassName?: string;
}
export function MetricValue({ metric, compare = true, prefix, isWrappable = false, valueClassName = "font-semibold" }: MetricValueProps) {
  if (metric === undefined) return <span className="text-text-secondary">Не задано</span>;
  if (hasNoTimeReports(metric)) return <span className="relative text-text-secondary"><span aria-hidden="true">—</span><span className="sr-only">{reasonLabel(metric.reason)}</span></span>;
  return <div className="tabular flex min-w-0 flex-col gap-1 [overflow-wrap:break-word]">
    {metric.value === null ? <span className="font-semibold">{valueLabel(metric.value, metric.unit, metric.reason)}</span>
      : <span className={valueClassName}><PrecisionValue {...valueTexts(metric, metric.value, isWrappable)} prefix={prefix} /></span>}
    {showsChange(metric, compare) ? <span className="text-xs text-text-secondary">
      {metric.change === null || metric.change === undefined ? reasonLabel(metric.change_reason) : <PrecisionValue {...changeLabels(metric.change, metric.change_kind)} />}
    </span> : null}
    {showsPreviousReason(metric, compare) ? <span className="text-xs text-text-secondary">Прошлый период: {reasonLabel(metric.previous_reason)}</span> : null}
    {showsLowSample(metric) ? <span className="text-xs text-text-secondary">{LOW_SAMPLE_NOTE}</span> : null}
  </div>;
}
/** Only the change of a metric against the previous period, or why there is none; for a column of its own. */
export function MetricChange({ metric }: { readonly metric: Metric | undefined }) {
  if (metric === undefined || (metric.change === undefined && metric.change_reason === undefined)) return <span className="text-text-secondary">Нет сравнения</span>;
  return <span className="tabular [overflow-wrap:break-word]">
    {metric.change === null || metric.change === undefined ? reasonLabel(metric.change_reason ?? metric.previous_reason) : <PrecisionValue {...changeLabels(metric.change, metric.change_kind)} />}
  </span>;
}
