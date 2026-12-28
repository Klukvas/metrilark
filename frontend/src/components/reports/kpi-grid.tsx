"use client";

import { METRIC_LABELS, MetricValue, valueLabel } from "@/components/reports/metric";
import { definitionsVersionLabel, ESTIMATE_NOTE, LEGACY_DAYS_NOTE, METRIC_DEFINITIONS, isOverviewMetric, USAGE_MONTH_NOTE, type OverviewMetric } from "@/lib/reports/metric-definitions";
import { comparisonFailed, metricsHaveNoBase } from "@/lib/reports/comparison-base";
import type { Metric, Report } from "@/lib/reports/types";
import { formatDay } from "@/lib/time/format";
import type { GoalId } from "@/lib/url/ids";
import { GOAL_METRICS, type MetricKey } from "@/lib/url/report-state";

/**
 * The overview KPI (plan, «Основной экран аналитики»): each card picks the
 * chart's metric, shows the value with its comparison and the reason of any
 * null, marks estimates and small samples, and opens its definition. Goal
 * metrics appear only with a goal (D8). One block below names the version of
 * the definitions and the UTC-month note of ADR-0002 §4 (D18, D19).
 */

export interface KpiGridProps {
  readonly report: Report;
  /** The chart's metric from the URL. */
  readonly selected: MetricKey;
  readonly onSelect: (metric: MetricKey) => void;
  readonly goal: GoalId | null;
  /** The comparison switch of the URL: off, no card shows a comparison even if the report carries one. */
  readonly isCompareOn?: boolean;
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

function KpiCard({ metric, isSelected, onSelect, hasComparison, isServerConfirmed }: KpiCardProps) {
  const label = METRIC_LABELS[metric.key];
  return <li className={`flex min-w-0 flex-col gap-1 rounded-card border p-2 sm:gap-2 sm:p-3 ${isSelected ? "border-selected-indicator" : "border-border"}`}>
    <button type="button" aria-pressed={isSelected} onClick={onSelect}
      className={`min-h-11 rounded-control px-2 text-left text-sm leading-tight ${isSelected ? "bg-selected font-semibold text-on-selected" : "hover:bg-surface-raised"}`}>{label}</button>
    <div className="px-2 text-lg"><MetricValue metric={metric} compare={hasComparison} /></div>
    <div className="flex flex-col gap-1 px-2">
      <FractionParts metric={metric} />
      {isServerConfirmed ? <span className="text-xs text-text-secondary">Подтверждено сервером</span> : null}
      {metric.estimate ? <span className="text-xs text-text-secondary">Приблизительно</span> : null}
    </div>
    {/* On a phone the definitions sit in one block under the grid: eight folded cards would push the chart down. */}
    <details className="hidden px-2 text-xs sm:block">
      <summary className="min-h-11 cursor-pointer py-2 font-semibold">Как считается<span className="sr-only"> — {label}</span></summary>
      <p>{METRIC_DEFINITIONS[metric.key]}</p>
      {metric.estimate ? <p className="mt-1 text-text-secondary">{ESTIMATE_NOTE}</p> : null}
    </details>
  </li>;
}

export function KpiGrid({ report, selected, onSelect, goal, isCompareOn = true }: KpiGridProps) {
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
    <details className="text-xs sm:hidden">
      <summary className="min-h-11 cursor-pointer py-2 font-semibold">Как считаются показатели</summary>
      <dl className="flex flex-col gap-2">
        {metrics.map((metric) => <div key={metric.key}><dt className="font-semibold">{METRIC_LABELS[metric.key]}</dt><dd className="text-text-secondary">{METRIC_DEFINITIONS[metric.key]}</dd></div>)}
      </dl>
    </details>
    <details className="text-xs text-text-secondary">
      <summary className="min-h-11 cursor-pointer py-2 font-semibold text-text-primary">{definitionsVersionLabel(report.metrics_v)}</summary>
      <p>{USAGE_MONTH_NOTE}</p>
      {legacyDays.length > 0 ? <p className="mt-1">Дни {legacyDays.map(formatDay).join(", ")} посчитаны {LEGACY_DAYS_NOTE} метрик.</p> : null}
    </details>
  </div>;
}
