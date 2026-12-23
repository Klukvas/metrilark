import { referenceProjects } from "./project-catalog";
import { overviewReference } from "./overview-reference";
import type { Report, ReportContext } from "@/lib/reports/types";

type Blocks = { readonly context: ReportContext; readonly overview: Report; readonly timeseries: Report; readonly breakdown: Report };

/** Alternate projects have their own envelopes; no Kyiv buckets are relabelled. */
export const alternateReports: ReadonlyMap<string, Blocks> = new Map(referenceProjects
  .filter((project) => project.project_id !== overviewReference.scope.project_id)
  .map((project) => {
    const envelope: Report = {
      ...overviewReference,
      scope: { ...overviewReference.scope, project_id: project.project_id },
      period: { ...overviewReference.period, timezone: project.timezone },
      data: {}, errors: [], data_gaps: project.data_gaps,
    };
    const isZero = project.collection.status === "never_received"
      && project.metrics.some((metric) => metric.key === "pageviews" && metric.value === 0)
      && project.metrics.every((metric) => metric.value === 0 || (metric.value === null && metric.reason === "no_denominator"));
    const unavailable = (block: "timeseries" | "breakdown"): Report => ({
      ...envelope, errors: [{ code: "temporarily_unavailable", block, message: "Для этого проекта нет эталона блока." }],
    });
    const blocks: Blocks = {
      context: { project_timezone: project.timezone, first_analytic_date: "2026-03-01" },
      overview: { ...envelope, data: { metrics: project.metrics } },
      timeseries: isZero ? { ...envelope, data: { timeseries: { metric: "pageviews", interval: "day", unit: "count", estimate: false, points: [] } } } : unavailable("timeseries"),
      breakdown: isZero ? { ...envelope, data: { breakdown: { dimension: "path", scope: "event", limit: 10, truncated: false, daily_tail_folded: false, rows: [], other: null } } } : unavailable("breakdown"),
    };
    return [project.project_id, blocks] as const;
  }));
