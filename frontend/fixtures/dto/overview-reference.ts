import { timeseriesGaps } from "./timeseries-reference";
import { partial_error } from "./partial-error";
import type { Report } from "@/lib/reports/types";

const base = partial_error.cases[0]?.response;
if (!base) throw new Error("Overview fixture missing");
export const overviewReference: Report = {
  ...base, errors: [], data: { ...base.data, comparison: { from: "2026-10-25", to: "2026-10-31" }, metrics: base.data.metrics?.map((metric) => ({ ...metric, previous: 0, change: null, change_kind: metric.unit === "fraction" ? "absolute" : "relative", change_reason: "no_baseline" })) ?? [] },
};
export const overviewZero: Report = {
  ...overviewReference, data: { ...overviewReference.data, metrics: overviewReference.data.metrics?.map((metric) => metric.unit === "ratio" || metric.unit === "fraction" || metric.unit === "seconds" ? { ...metric, value: null, reason: "no_denominator", numerator: 0, denominator: 0, low_sample: true } : { ...metric, value: 0 }) ?? [] },
};
export const overviewIncomplete: Report = {
  ...overviewReference, data: { ...overviewReference.data, metrics: overviewReference.data.metrics?.map((metric) => ({ ...metric, previous: null, change: null, change_reason: "incomplete_baseline" })) ?? [] },
};

if (!timeseriesGaps?.data.timeseries) throw new Error("Gap timeseries fixture missing");
const currentGapTotal = timeseriesGaps.data.timeseries.points.reduce((sum, point) => sum + (point.value ?? 0), 0);
const previousGapTotal = timeseriesGaps.data.timeseries.points.reduce((sum, point) => sum + (point.previous ?? 0), 0);
export const overviewGaps: Report = {
  ...overviewReference, period: timeseriesGaps.period, scope: timeseriesGaps.scope,
  data_gaps: timeseriesGaps.data_gaps,
  data: { ...overviewReference.data, metrics: overviewReference.data.metrics?.map((metric) => metric.key === "pageviews" ? {
    key: "pageviews", unit: "count", value: currentGapTotal, previous: previousGapTotal,
    estimate: false, suppressed: false, change_kind: "relative", change: 0.0154,
  } : metric.key === "views_per_visit" ? { ...metric, value: 1.5456, numerator: currentGapTotal } : metric) ?? [] },
};
