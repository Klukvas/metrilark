"use client";

import { useId } from "react";

import { METRIC_LABELS, reasonLabel, valueLabel } from "@/components/reports/metric";
import { chartSegments, gapBands, PLOT, pointX, pointY, type SeriesPoint } from "@/lib/reports/chart-geometry";
import { axisLabelIndices, chartScale, compactTickLabel } from "@/lib/reports/chart-scale";
import { COMPARISON_FAILED_NOTE, comparisonFailed, hasComparisonBase, NO_COMPARISON_BASE_NOTE } from "@/lib/reports/comparison-base";
import { HOURLY_VISITORS_DEFINITION, LEGACY_DAYS_NOTE, SERIES_UNIT_LABELS } from "@/lib/reports/metric-definitions";
import { axisPointLabel, isLegacyPoint, isPointInGap, momentLabel, pointLabel } from "@/lib/reports/series-points";
import type { Report } from "@/lib/reports/types";
import { formatDayRange } from "@/lib/time/format";
import { HOUR_INTERVAL_MAX_DAYS, INTERVALS, type Interval } from "@/lib/url/report-state";

/**
 * The series of the metric chosen in the KPI (plan, «Основной экран аналитики»).
 * Null breaks the line and is never drawn as zero; data gaps are hatched bands
 * labelled «Данные недоступны»; the interval that is not closed yet is its own
 * dashed segment; the previous period is a labelled dashed line; days of the
 * previous metric definitions are marked. Every label is React text, and the
 * exact values are in a keyboard-reachable table.
 */

type Series = NonNullable<Report["data"]["timeseries"]>;

export interface MetricChartProps {
  readonly report: Report;
  /** The URL interval, for the interval buttons; the series says which one it was built with. */
  readonly interval: Interval;
  /** `hour` is offered only for a period up to 31 days. */
  readonly isHourAvailable: boolean;
  readonly onIntervalChange: (interval: Interval) => void;
  /** False when the comparison is switched off: no previous-period line, legend or column even if the report carries one. */
  readonly isCompareOn?: boolean;
  /** The screen's other report (the cards) lists the comparison among its errors: the chart says so too. */
  readonly isComparisonFailed?: boolean;
}

const INTERVAL_LABELS: Readonly<Record<Interval, string>> = { hour: "По часам", day: "По дням", week: "По неделям", month: "По месяцам" };
const INTERVAL_HEADINGS: Readonly<Record<Interval, string>> = { hour: "Час", day: "День", week: "Неделя", month: "Месяц" };
const GAP_LABEL = "Данные недоступны";
const INCOMPLETE_LABEL = "Интервал ещё не закрыт";
const GAP_LABEL_Y = 30;

const metricTitle = (series: Series): string => (series.unit === "visitors" ? "Посетители за час" : METRIC_LABELS[series.metric]);

/** Only the points matching `keep` stay, the others become null, so a path covers just those points. */
const masked = (points: readonly SeriesPoint[], keep: (point: SeriesPoint, index: number) => boolean): readonly SeriesPoint[] =>
  points.map((point, index) => (keep(point, index) ? point : { ...point, value: null }));

/** Each not-yet-closed point joined to the point before it: drawn apart from the closed part of the line. */
function incompleteSegments(points: readonly SeriesPoint[], max: number): readonly string[] {
  return points.flatMap((point, index) => point.incomplete
    ? chartSegments(masked(points, (_, position) => position === index || position === index - 1), "value", max)
    : []);
}

/** The values the chart draws, on which the scale is built. */
function drawnValues(series: Series, hasComparison: boolean): readonly number[] {
  return series.points.flatMap((point) => [point.value, hasComparison ? point.previous : null]).filter((value): value is number => typeof value === "number");
}

/** How many X labels fit: an hour label is long, the others are a day and a month. */
const MAX_AXIS_LABELS: Readonly<Record<Interval, number>> = { hour: 4, day: 7, week: 5, month: 5 };

/** A week or a month is labelled by its first day on the axis; the table has the whole range. */
const axisLabel = (point: SeriesPoint | undefined, interval: Interval, timeZone: string): string => (point ? axisPointLabel(point, interval, timeZone) : "");

function IntervalButtons({ interval, isHourAvailable, onIntervalChange }: Omit<MetricChartProps, "report">) {
  const hintId = useId();
  return <div className="flex flex-col gap-1">
    <div role="group" aria-label="Интервал графика" className="flex flex-wrap gap-2">
      {INTERVALS.map((option) => {
        const isCurrent = option === interval;
        const isUnavailable = option === "hour" && !isHourAvailable;
        return <button key={option} type="button" aria-pressed={isCurrent} disabled={isUnavailable} aria-describedby={isUnavailable ? hintId : undefined} onClick={() => onIntervalChange(option)}
          className={`min-h-11 rounded-control border px-3 text-sm disabled:cursor-not-allowed disabled:opacity-60 ${isCurrent ? "border-selected-indicator bg-selected font-semibold text-on-selected" : "border-control-border bg-surface hover:bg-surface-raised"}`}>{INTERVAL_LABELS[option]}</button>;
      })}
    </div>
    {isHourAvailable ? null : <p id={hintId} className="text-xs text-text-secondary">По часам — только для периода до {HOUR_INTERVAL_MAX_DAYS} дня.</p>}
  </div>;
}

function Legend({ report, series, hasComparison, hasLegacy }: { readonly report: Report; readonly series: Series; readonly hasComparison: boolean; readonly hasLegacy: boolean }) {
  const comparison = report.data.comparison;
  const timeZone = report.period.timezone;
  return <ul aria-label="Обозначения графика" className="flex flex-wrap gap-x-4 gap-y-1 text-xs">
    <li>━━ Выбранный период</li>
    {hasComparison && comparison ? <li>┄┄ Прошлый период: {formatDayRange(comparison.from, comparison.to)}{comparison.until ? `, учтён до ${momentLabel(comparison.until, timeZone)}` : ""}</li> : null}
    {series.points.some((point) => point.incomplete) ? <li>╌╌ {INCOMPLETE_LABEL}</li> : null}
    {report.data_gaps.some((gap) => gap.in_comparison !== true) ? <li>▨ {GAP_LABEL}: событий за эти интервалы нет, это не ноль</li> : null}
    {report.data_gaps.some((gap) => gap.in_comparison === true) ? <li>В прошлом периоде есть интервалы без данных</li> : null}
    {hasLegacy ? <li>◇ Посчитано {LEGACY_DAYS_NOTE} метрик</li> : null}
  </ul>;
}

function Plot({ report, series, hasComparison, legacy }: { readonly report: Report; readonly series: Series; readonly hasComparison: boolean; readonly legacy: readonly boolean[] }) {
  const baseId = useId();
  const titleId = `${baseId}-title`;
  const descriptionId = `${baseId}-description`;
  const hatchId = `hatch-${baseId.replace(/[^A-Za-z0-9_-]/g, "")}`;
  const { points } = series;
  const { max, ticks } = chartScale(series.unit, drawnValues(series, hasComparison));
  const bands = gapBands(points, report.data_gaps);
  const closed = masked(points, (point) => !point.incomplete);
  return <div className="chart-plot">
    <div className="chart-y-labels" role="group" aria-label="Шкала значений">
      {[...ticks].reverse().map((tick) => <span key={tick} className="chart-axis" style={{ top: `${(1 - tick / max) * 100}%` }}>{compactTickLabel(tick, series.unit) ?? valueLabel(tick, series.unit)}</span>)}
    </div>
    <svg viewBox="0 0 800 240" role="img" aria-labelledby={`${titleId} ${descriptionId}`} className="w-full" data-testid="metric-chart">
      <title id={titleId}>{metricTitle(series)} · {INTERVAL_LABELS[series.interval].toLowerCase()}</title>
      <desc id={descriptionId}>Сплошная линия — выбранный период{hasComparison ? ", пунктир — прошлый" : ""}. Штриховая часть — интервал, который ещё не закрыт. Заштрихованные полосы — данные недоступны, линия там прерывается. Точные значения — в таблице под графиком, её можно раскрыть.</desc>
      <defs><pattern id={hatchId} width="8" height="8" patternUnits="userSpaceOnUse" patternTransform="rotate(45)"><line x1="0" y1="0" x2="0" y2="8" className="chart-gap-hatch" /></pattern></defs>
      {ticks.map((tick) => <line key={tick} x1={PLOT.left} x2={PLOT.right} y1={pointY(tick, max)} y2={pointY(tick, max)} className="chart-grid" />)}
      {bands.map((band, index) => <g key={index} data-testid="chart-gap">
        <rect x={band.x} y={PLOT.baseline - PLOT.height} width={band.width} height={PLOT.height} fill={`url(#${hatchId})`} />
        <text x={band.x + 4} y={GAP_LABEL_Y} className="chart-axis">{GAP_LABEL}</text>
      </g>)}
      {hasComparison ? chartSegments(points, "previous", max).map((path, index) => <path key={`previous-${index}`} d={path} className="chart-previous" data-testid="chart-previous" />) : null}
      {chartSegments(closed, "value", max).map((path, index) => <path key={`current-${index}`} d={path} className="chart-current" data-testid="chart-current" />)}
      {incompleteSegments(points, max).map((path, index) => <path key={`incomplete-${index}`} d={path} className="chart-incomplete" data-testid="chart-incomplete" />)}
      {points.map((point, index) => point.value === null ? null : legacy[index]
        ? <rect key={point.start} x={pointX(index, points.length) - 4} y={pointY(point.value, max) - 4} width="8" height="8" className="chart-legacy-point" data-testid="chart-legacy-point" />
        : <circle key={point.start} cx={pointX(index, points.length)} cy={pointY(point.value, max)} r="3" className="chart-point" />)}
    </svg>
  </div>;
}

function rowNotes(point: SeriesPoint, isInGap: boolean, isLegacy: boolean): readonly string[] {
  return [
    point.incomplete ? "ещё не закрыт" : null,
    isInGap && point.value !== null ? "часть интервала без данных" : null,
    isLegacy ? LEGACY_DAYS_NOTE : null,
    point.low_sample === true ? "мало данных" : null,
  ].filter((note): note is string => note !== null);
}

function previousLabel(point: SeriesPoint, unit: Series["unit"]): string {
  if (point.previous === undefined) return point.previous_reason === undefined ? "Не запрошено" : reasonLabel(point.previous_reason);
  return point.previous === null ? reasonLabel(point.previous_reason) : valueLabel(point.previous, unit);
}

function ValuesTable({ report, series, hasComparison, legacy }: { readonly report: Report; readonly series: Series; readonly hasComparison: boolean; readonly legacy: readonly boolean[] }) {
  const timeZone = report.period.timezone;
  const title = metricTitle(series);
  return <details><summary className="min-h-11 cursor-pointer py-2 text-sm font-semibold">Точные значения</summary>
    <div className="max-w-full overflow-x-auto"><table className="tabular w-full text-sm">
      <caption className="sr-only">{title}: {INTERVAL_LABELS[series.interval].toLowerCase()} за выбранный период</caption>
      <thead><tr className="text-left text-xs text-text-secondary">
        <th scope="col" className="py-2">{INTERVAL_HEADINGS[series.interval]} · {timeZone}</th><th scope="col" className="p-2 text-right">{title}</th>{hasComparison ? <th scope="col" className="p-2 text-right">Прошлый период</th> : null}
      </tr></thead>
      <tbody>{series.points.map((point, index) => {
        const notes = rowNotes(point, isPointInGap(point, report.data_gaps), legacy[index] ?? false);
        return <tr key={point.start} className="border-t border-border">
          <th scope="row" className="py-2 text-left font-normal">{pointLabel(point, series.interval, timeZone)}{notes.length > 0 ? <span className="text-text-secondary"> · {notes.join(" · ")}</span> : null}</th>
          <td className="p-2 text-right">{valueLabel(point.value, series.unit, point.reason)}</td>
          {hasComparison ? <td className="p-2 text-right">{previousLabel(point, series.unit)}</td> : null}
        </tr>;
      })}</tbody>
    </table></div>
  </details>;
}

export function MetricChart({ report, interval, isHourAvailable, onIntervalChange, isCompareOn = true, isComparisonFailed: isFailedElsewhere = false }: MetricChartProps) {
  const series = report.data.timeseries;
  if (series === undefined) return null;
  const { points } = series;
  const comparison = isCompareOn ? report.data.comparison : undefined;
  // Without a base the previous period is one short note, not a flat dashed line and a column of zeros.
  const isComparisonFailed = isCompareOn && (isFailedElsewhere || comparisonFailed(report));
  const hasComparison = !isComparisonFailed && comparison !== undefined && hasComparisonBase(points);
  const legacyDays = report.legacy_metrics_v_days ?? [];
  const legacy = points.map((point) => isLegacyPoint(point, legacyDays, report.period.timezone));
  const firstNull = points.find((point) => point.value === null);
  const hasNoValues = points.length > 0 && points.every((point) => point.value === null);
  return <div className="flex min-w-0 flex-col gap-3">
    <IntervalButtons interval={interval} isHourAvailable={isHourAvailable} onIntervalChange={onIntervalChange} />
    {series.unit === "count" ? null : <p className="text-xs text-text-secondary">Единица: {SERIES_UNIT_LABELS[series.unit]}</p>}
    {series.unit === "visitors" ? <p className="text-sm">{HOURLY_VISITORS_DEFINITION}</p> : null}
    <Legend report={report} series={series} hasComparison={hasComparison} hasLegacy={legacy.some(Boolean)} />
    {isComparisonFailed ? <p className="text-xs text-text-secondary">{COMPARISON_FAILED_NOTE}</p> : comparison !== undefined && !hasComparison ? <p className="text-xs text-text-secondary">{NO_COMPARISON_BASE_NOTE}</p> : null}
    {hasNoValues ? <p className="rounded-card border border-border bg-surface-raised p-3 text-sm">Значений для графика нет: {reasonLabel(firstNull?.reason).toLowerCase()}.</p> : null}
    <Plot report={report} series={series} hasComparison={hasComparison} legacy={legacy} />
    <div className="chart-x-labels text-text-secondary" role="group" aria-label="Подписи оси времени">
      {axisLabelIndices(points.length, MAX_AXIS_LABELS[series.interval]).map((index) => <span key={index} className={index % 2 === 1 ? "max-sm:hidden" : undefined} style={{ left: `${pointX(index, points.length) / 8}%` }}>{axisLabel(points[index], series.interval, report.period.timezone)}</span>)}
    </div>
    {points.length === 0 ? <p>За выбранный период точек пока нет.</p> : null}
    <ValuesTable report={report} series={series} hasComparison={hasComparison} legacy={legacy} />
  </div>;
}
