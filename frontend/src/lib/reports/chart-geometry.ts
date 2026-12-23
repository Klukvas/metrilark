import type { Report } from "@/lib/reports/types";

/**
 * Geometry of the report line charts (a 800×240 viewBox): points evenly along
 * the x axis by index, values from the baseline up. Shared by the stage-1
 * overview chart and the stage-4 metric chart.
 */

export type SeriesPoint = NonNullable<Report["data"]["timeseries"]>["points"][number];
type DataGap = Report["data_gaps"][number];

export const PLOT = { left: 48, right: 752, baseline: 228, height: 192 } as const;
const PLOT_WIDTH = PLOT.right - PLOT.left;

export const pointStep = (count: number): number => PLOT_WIDTH / Math.max(1, count - 1);
export const pointX = (index: number, count: number): number => PLOT.left + index * pointStep(count);
export const pointY = (value: number, max: number): number => PLOT.baseline - value / Math.max(1, max) * PLOT.height;

/** Null splits the line. A real zero remains a plotted point on the baseline. */
export function chartSegments(points: readonly SeriesPoint[], field: "value" | "previous", max: number): readonly string[] {
  return points.reduce<readonly string[]>((segments, point, index) => {
    const value = point[field];
    if (value === null || value === undefined) return [...segments, ""];
    const x = pointX(index, points.length);
    const y = pointY(value, max);
    const current = segments.at(-1) ?? "";
    return [...segments.slice(0, -1), `${current}${current ? " L" : "M"}${x.toFixed(2)},${y.toFixed(2)}`];
  }, [""]).filter(Boolean);
}

/** x of a moment: inside the point whose `[start, end)` holds it, proportionally; clipped to the plot. */
function timeX(moment: number, points: readonly SeriesPoint[]): number {
  const step = pointStep(points.length);
  const index = points.findIndex((point) => Date.parse(point.start) <= moment && moment < Date.parse(point.end));
  const point = points[index];
  if (point === undefined) return moment < Date.parse(points[0]?.start ?? "") ? PLOT.left : PLOT.right;
  const share = (moment - Date.parse(point.start)) / (Date.parse(point.end) - Date.parse(point.start));
  return Math.min(PLOT.right, pointX(index, points.length) + share * step);
}

export interface Band {
  readonly x: number;
  readonly width: number;
}

/** Bands of the current period's data gaps (`in_comparison` gaps belong to the previous period). */
export function gapBands(points: readonly SeriesPoint[], gaps: readonly DataGap[]): readonly Band[] {
  if (points.length === 0) return [];
  return gaps.filter((gap) => gap.in_comparison !== true).flatMap((gap) => {
    const from = timeX(Date.parse(gap.from), points);
    const to = timeX(Date.parse(gap.to), points);
    return to > from ? [{ x: from, width: to - from }] : [];
  });
}
