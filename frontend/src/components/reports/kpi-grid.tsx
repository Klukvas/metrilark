"use client";

import { METRIC_LABELS, MetricValue, valueLabel } from "@/components/reports/metric";
import { definitionsVersionLabel, ESTIMATE_NOTE, LEGACY_DAYS_NOTE, METRIC_DEFINITIONS, isOverviewMetric, USAGE_MONTH_NOTE, type OverviewMetric } from "@/lib/reports/metric-definitions";
import { comparisonFailed, metricsHaveNoBase } from "@/lib/reports/comparison-base";
import type { Metric, Report, ReportContext } from "@/lib/reports/types";
import { formatDay } from "@/lib/time/format";
import type { GoalId } from "@/lib/url/ids";
import { GOAL_METRICS, type MetricKey } from "@/lib/url/report-state";

/**
 * The overview KPI (plan, «Основной экран аналитики»): each card picks the
 * chart's metric, shows the value with its comparison and the reason of any
 * null, marks estimates with «≈» and small samples. Goal metrics appear only
 * with a goal (D8). One disclosure below holds the definitions, the estimate
 * note, the first analytic day, the definitions version and the UTC-month note
 * of ADR-0002 §4 (D18, D19).
 */

export interface KpiGridProps {
  readonly report: Report;
  /** The chart's metric from the URL. */
  readonly selected: MetricKey;
  readonly onSelect: (metric: MetricKey) => void;
  readonly goal: GoalId | null;
  /** The comparison switch of the URL: off, no card shows a comparison even if the report carries one. */
  readonly isCompareOn?: boolean;
  /** The project's first analytic day: shown in «Как считаются показатели». */
  readonly context?: ReportContext;
}

function FractionParts({ metric }: { readonly metric: Metric }) {
  if (metric.key !== "conversion_rate" || metric.numerator === undefined || metric.denominator === undefined) return null;
  return <span className="tabular text-xs text-text-secondary">{valueLabel(metric.numerator, "count")} из {valueLabel(metric.denominator, "count")} посетителей по дням</span>;
}

interface KpiCardProps {
  readonly metric: OverviewMetric;
  readonly isSelected: boolean;
  readonly onSelect: () => void;
  readonly hasComparison: boolean;
  /** goal_events of a server goal (its conversion has no visitor identity): metrics.md «Цели и конверсия». */
  readonly isServerConfirmed: boolean;
}

/** An estimate shows «≈» before its number; zero is exact and a missing value has its reason instead. */
const showsEstimateSign = (metric: Metric): boolean => Boolean(metric.estimate) && typeof metric.value === "number" && metric.value > 0;

/** U+202F after «≈»: a narrow space that never breaks the sign away from its number. */
const ESTIMATE_SIGN = <><span aria-hidden="true" title="Приблизительное значение">≈{"\u202f"}</span><span className="sr-only">Приблизительно: </span></>;

const VALUE_CLASS = "kpi-value text-[1.625rem] leading-8 font-semibold tracking-[-0.01em] sm:text-3xl sm:leading-9";

/**
 * The whole card selects the chart's metric: the label's button stretches over
 * the card (`after:absolute`), so the markup and its name stay one button.
 * A rounded value («Точно:») sits above that layer and keeps its own focus and hover.
 */
function KpiCard({ metric, isSelected, onSelect, hasComparison, isServerConfirmed }: KpiCardProps) {
  return <li className={`relative flex min-w-0 flex-col gap-1 rounded-card border p-3 has-[button:focus-visible]:outline-2 has-[button:focus-visible]:outline-offset-2 has-[button:focus-visible]:outline-focus has-[button:focus-visible]:outline-solid sm:p-4 ${isSelected ? "border-selected-indicator bg-selected ring-1 ring-inset ring-selected-indicator" : "border-border hover:bg-surface-raised"}`}>
    <button type="button" aria-pressed={isSelected} onClick={onSelect}
      className={`text-left text-[0.8125rem] leading-tight focus-visible:outline-none after:absolute after:inset-0 after:rounded-card after:content-[''] ${isSelected ? "font-semibold text-on-selected" : "font-medium text-text-primary"}`}>{METRIC_LABELS[metric.key]}</button>
    <div className="min-w-0 [&_.precise-value[role=group]]:relative [&_.precise-value[role=group]]:z-[1]">
      <MetricValue metric={metric} compare={hasComparison} prefix={showsEstimateSign(metric) ? ESTIMATE_SIGN : undefined} isWrappable valueClassName={VALUE_CLASS} />
    </div>
    <div className="flex flex-col gap-1">
      <FractionParts metric={metric} />
      {isServerConfirmed ? <span className="text-xs text-text-secondary">Подтверждено сервером</span> : null}
    </div>
  </li>;
}

export function KpiGrid({ report, selected, onSelect, goal, isCompareOn = true, context }: KpiGridProps) {
  const metrics = (report.data.metrics ?? []).filter(isOverviewMetric).filter((metric) => goal !== null || !GOAL_METRICS.has(metric.key));
  const legacyDays = report.legacy_metrics_v_days ?? [];
  const isServerGoal = metrics.some((metric) => metric.key === "conversion_rate" && metric.reason === "no_visitor_identity");
  if (metrics.length === 0) return null;
  // One source for the cards and the chart: the switch, the report's comparison block, and a base to compare with.
  const hasComparison = isCompareOn && !comparisonFailed(report) && report.data.comparison !== undefined && !metricsHaveNoBase(metrics);
  return <div className="flex min-w-0 flex-col gap-3">
    <ul aria-label="Показатели" className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,max(7rem,calc(50%_-_0.25rem_-_1px))),1fr))] gap-2 sm:grid-cols-2 sm:gap-3 lg:grid-cols-4">
      {metrics.map((metric) => <KpiCard key={metric.key} metric={metric} isSelected={metric.key === selected} onSelect={() => onSelect(metric.key)} hasComparison={hasComparison}
        isServerConfirmed={isServerGoal && metric.key === "goal_events"} />)}
    </ul>
    {/* Every explanation of the block in one place, at every width: eight folded cards would push the chart down. */}
    <details className="text-xs">
      <summary className="min-h-11 w-fit cursor-pointer py-2 text-sm font-semibold text-selected-indicator underline underline-offset-4">Как считаются показатели</summary>
      <dl className="flex flex-col gap-2">
        {metrics.map((metric) => <div key={metric.key}><dt className="font-semibold">{METRIC_LABELS[metric.key]}</dt><dd className="text-text-secondary">{METRIC_DEFINITIONS[metric.key]}</dd></div>)}
      </dl>
      <div className="mt-3 flex flex-col gap-1 text-text-secondary">
        {metrics.some((metric) => metric.estimate) ? <p>{ESTIMATE_NOTE}</p> : null}
        {context ? <p className="tabular">Первый аналитический день: {formatDay(context.first_analytic_date)} · {context.project_timezone}</p> : null}
        <p>{definitionsVersionLabel(report.metrics_v)}</p>
        <p>{USAGE_MONTH_NOTE}</p>
        {legacyDays.length > 0 ? <p>Дни {legacyDays.map(formatDay).join(", ")} посчитаны {LEGACY_DAYS_NOTE} метрик.</p> : null}
      </div>
    </details>
  </div>;
}
