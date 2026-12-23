import type { Report } from "@/lib/reports/types";
import { shiftDate } from "@/lib/url/period";

import { timeseries } from "./timeseries";

/**
 * A daily series where the first two days were built by the previous metric
 * definitions and read from frozen aggregates (ADR-0006 пп. 6–7, ADR-0008 п. 2):
 * `legacy_metrics_v_days` marks them, as days of the report timezone. The corpus
 * has no such case (G6).
 */
const base = timeseries.cases.find((item) => item.id === "ts-day-compare")?.response;
if (!base) throw new Error("The shared daily timeseries fixture is missing");

export const LEGACY_METRICS_V = base.metrics_v + 1;
export const LEGACY_DAYS: readonly string[] = [base.period.from, shiftDate(base.period.from, 1)];

export const legacyMetricsSeries: Report = { ...base, metrics_v: LEGACY_METRICS_V, legacy_metrics_v_days: [...LEGACY_DAYS] };
