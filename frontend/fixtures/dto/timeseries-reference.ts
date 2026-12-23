import { timeseries } from "./timeseries";
import type { Report } from "@/lib/reports/types";

const base = timeseries.cases[0]?.response;
if (!base?.data.timeseries) throw new Error("Timeseries fixture missing");
const lastIndex = base.data.timeseries.points.length - 1;
/** Paired with overviewReference: pageviews total 2604, previous baseline 0. */
export const timeseriesZeroBaseline: Report = {
  ...base,
  data: { ...base.data, timeseries: { ...base.data.timeseries, points: base.data.timeseries.points.map((point, index) => ({
    ...point, value: index === lastIndex ? 358 : point.value, previous: 0,
  })) } },
};
export const timeseriesZero: Report = {
  ...timeseriesZeroBaseline,
  data: { ...timeseriesZeroBaseline.data, timeseries: { ...base.data.timeseries, points: base.data.timeseries.points.map((point) => ({ ...point, value: 0, previous: 0 })) } },
};

export const timeseriesGaps = timeseries.cases[3]?.response;
if (!timeseriesGaps?.data.timeseries) throw new Error("Gap timeseries fixture missing");
