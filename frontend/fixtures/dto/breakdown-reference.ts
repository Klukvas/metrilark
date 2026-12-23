import { overviewGaps } from "./overview-reference";
import { breakdown } from "./breakdown";
import type { Report } from "@/lib/reports/types";
const base = breakdown.cases[0]?.response;
if (!base?.data.breakdown) throw new Error("Breakdown fixture missing");
/** Paired with the 2604-pageview reference overview; shared JSON stays immutable. */
export const breakdownReference: Report = {
  ...base,
  data: { ...base.data, breakdown: { ...base.data.breakdown, other: base.data.breakdown.other ? {
    ...base.data.breakdown.other, metrics: base.data.breakdown.other.metrics.map((metric) => metric.key === "pageviews" ? { ...metric, value: 783 } : metric),
  } : null } },
};
export const breakdownZero: Report = {
  ...base, data: { ...base.data, breakdown: { ...base.data.breakdown, rows: [], other: null, truncated: false, daily_tail_folded: false } },
};

const gapPageviews = overviewGaps.data.metrics?.find((metric) => metric.key === "pageviews")?.value ?? 0;
const listedPageviews = base.data.breakdown.rows.reduce((sum, row) => sum + (row.metrics.find((metric) => metric.key === "pageviews")?.value ?? 0), 0);
export const breakdownGaps: Report = {
  ...breakdownReference, period: overviewGaps.period, scope: overviewGaps.scope, data_gaps: overviewGaps.data_gaps,
  data: { ...breakdownReference.data, breakdown: { ...base.data.breakdown, other: base.data.breakdown.other ? {
    ...base.data.breakdown.other, metrics: base.data.breakdown.other.metrics.map((metric) => metric.key === "pageviews" ? { ...metric, value: gapPageviews - listedPageviews } : metric),
  } : null } },
};
