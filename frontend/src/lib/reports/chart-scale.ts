import type { SeriesUnit } from "@/lib/reports/metric-definitions";

/**
 * The scale of the report line charts: «round» Y ticks (0 / 250 / 500, not
 * 0 / 251 / 502) and a readable number of X labels for any period length.
 */

export interface ChartScale {
  /** The top of the Y axis: the last tick. */
  readonly max: number;
  /** Ascending, from 0 to `max`. */
  readonly ticks: readonly number[];
}

const MAX_INTERVALS = 4;
const STEP_BASES = [1, 2, 2.5, 5, 10] as const;
const INTEGER_UNITS: ReadonlySet<SeriesUnit> = new Set(["count", "visitor_days", "visitors"]);

/** Floating-point noise out of `0.1 * 3`. */
const tidy = (value: number): number => Number(value.toPrecision(12));

/**
 * Of the 1 / 2 / 2.5 / 5 × 10ⁿ steps that cover `top` in at most four
 * intervals, the one that wastes the least room above the data (then the
 * finer one): 500 gives 0 / 250 / 500, 502 gives 0 / 200 / 400 / 600. A count
 * never gets a fractional step.
 */
export function niceScale(top: number, isInteger: boolean): ChartScale {
  const safeTop = Math.max(top, 1);
  const decade = Math.floor(Math.log10(safeTop / MAX_INTERVALS));
  const candidates = [decade - 1, decade, decade + 1].flatMap((exponent) => STEP_BASES.map((base) => tidy(base * 10 ** exponent)))
    .filter((step) => (!isInteger || Number.isInteger(step)) && Math.ceil(tidy(safeTop / step)) <= MAX_INTERVALS);
  const best = candidates.map((step) => ({ step, max: tidy(Math.ceil(tidy(safeTop / step)) * step) }))
    .reduce((chosen, option) => (option.max < chosen.max || (option.max === chosen.max && option.step < chosen.step) ? option : chosen));
  const ticks = Array.from({ length: Math.round(best.max / best.step) + 1 }, (_, index) => tidy(index * best.step));
  return { max: best.max, ticks };
}

/** A fraction always spans 0–100 %; the other units get a round scale over the highest value drawn. */
export function chartScale(unit: SeriesUnit, values: readonly number[]): ChartScale {
  if (unit === "fraction") return { max: 1, ticks: [0, 0.5, 1] };
  return niceScale(Math.max(1, ...values), INTEGER_UNITS.has(unit));
}

const compactCount = new Intl.NumberFormat("ru-RU", { notation: "compact", maximumFractionDigits: 1 });

/** The Y label of a count from 10 000 up is «12 тыс.», «1,2 млн»: the axis column stays narrow for any size; the table keeps the exact number. */
export function compactTickLabel(tick: number, unit: SeriesUnit): string | null {
  return INTEGER_UNITS.has(unit) && tick >= 10_000 ? compactCount.format(tick) : null;
}

/** Indices of the points to label on the X axis: evenly spread, always the first and the last. */
export function axisLabelIndices(count: number, maxLabels: number): readonly number[] {
  if (count <= 0) return [];
  if (count <= Math.max(2, maxLabels)) return Array.from({ length: count }, (_, index) => index);
  const labels = Math.max(2, maxLabels);
  const indices = Array.from({ length: labels }, (_, position) => Math.round(position * (count - 1) / (labels - 1)));
  return [...new Set(indices)];
}
