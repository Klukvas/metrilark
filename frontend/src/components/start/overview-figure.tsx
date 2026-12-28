import { METRIC_LABELS, MetricValue, valueLabel } from "@/components/reports/metric";
import { ProductFigure } from "@/components/start/section-parts";
import { SAMPLE_METRICS, SAMPLE_PERIOD, SAMPLE_POINTS } from "@/components/start/sample-data";
import { chartSegments, PLOT, pointX, pointY } from "@/lib/reports/chart-geometry";
import { axisLabelIndices, chartScale } from "@/lib/reports/chart-scale";
import { axisPointLabel } from "@/lib/reports/series-points";

/** The overview of a project: the cabinet's own numbers, chart geometry and chart styles over sample data. */

const CHART_METRIC = "pageviews";
const MAX_AXIS_LABELS = 7;

function Metrics() {
  return <ul className="grid grid-cols-2 gap-x-4 gap-y-5 lg:grid-cols-4">
    {SAMPLE_METRICS.map((metric) => <li key={metric.key} className="flex min-w-0 flex-col gap-2">
      <span className={`-ml-2 self-start rounded-control px-2 py-1 text-sm ${metric.key === CHART_METRIC ? "bg-selected font-semibold text-on-selected" : ""}`}>{METRIC_LABELS[metric.key]}</span>
      <div className="text-xl"><MetricValue metric={metric} /></div>
    </li>)}
  </ul>;
}

/** On a phone the plot keeps a readable height instead of its proportions; the lines keep their width at any scale. */
function Chart() {
  const { max, ticks } = chartScale("count", SAMPLE_POINTS.flatMap(({ value, previous }) => [value ?? 0, previous ?? 0]));
  return <div className="mt-6">
    <ul className="flex flex-wrap gap-x-4 gap-y-1 text-xs"><li>━━ Выбранный период</li><li>┄┄ Прошлый период</li></ul>
    <div className="chart-plot">
      <div className="chart-y-labels">
        {[...ticks].reverse().map((tick) => <span key={tick} className="chart-axis" style={{ top: `${(1 - tick / max) * 100}%` }}>{valueLabel(tick)}</span>)}
      </div>
      <svg viewBox="0 0 800 240" preserveAspectRatio="none" className="h-44 w-full sm:h-auto">
        {ticks.map((tick) => <line key={tick} x1={PLOT.left} x2={PLOT.right} y1={pointY(tick, max)} y2={pointY(tick, max)} className="chart-grid" />)}
        {chartSegments(SAMPLE_POINTS, "previous", max).map((path) => <path key={path} d={path} vectorEffect="non-scaling-stroke" className="chart-previous" />)}
        {chartSegments(SAMPLE_POINTS, "value", max).map((path) => <path key={path} d={path} vectorEffect="non-scaling-stroke" className="chart-current" />)}
      </svg>
    </div>
    <div className="chart-x-labels text-text-secondary">
      {axisLabelIndices(SAMPLE_POINTS.length, MAX_AXIS_LABELS).map((index, position) => <span key={index} className={position % 2 === 1 ? "max-sm:hidden" : undefined} style={{ left: `${pointX(index, SAMPLE_POINTS.length) / 8}%` }}>{SAMPLE_POINTS[index] === undefined ? null : axisPointLabel(SAMPLE_POINTS[index], "day", "UTC")}</span>)}
    </div>
  </div>;
}

export function OverviewFigure({ className }: { readonly className?: string }) {
  return <ProductFigure title="Обзор проекта" note={SAMPLE_PERIOD} {...(className === undefined ? {} : { className })}
    caption="Обзор проекта: показатели за четыре недели и график просмотров рядом с прошлым периодом. Здесь и ниже примеры с условными данными.">
    <Metrics />
    <Chart />
  </ProductFigure>;
}
