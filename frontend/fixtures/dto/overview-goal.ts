import type { components } from "@/lib/api/schema.gen";
import goalsInput from "@fixtures/dto/goals.json";
import type { Metric, Report } from "@/lib/reports/types";

import { overviewReference } from "./overview-reference";

/**
 * The overview with a goal (D8): the contract corpus has no such overview, so
 * the goal metrics come from `goals.json`, whose rows carry the same
 * `ReportMetric` shape — a browser goal with numerator and denominator, and a
 * server goal whose conversion has no visitor identity.
 */

type GoalsResult = components["schemas"]["GoalsResult"];

const goals = goalsInput.cases[0]?.response.data.goals as GoalsResult | undefined;
const browserGoal = goals?.rows.find((row) => row.source_class === "public_browser");
const serverGoal = goals?.rows.find((row) => row.source_class === "trusted_server");
if (!browserGoal || !serverGoal) throw new Error("goals.json lost its browser or server goal");

const withGoal = (metrics: readonly Metric[]): Report => ({
  ...overviewReference,
  data: { ...overviewReference.data, metrics: [...(overviewReference.data.metrics ?? []), ...metrics] },
});

export const overviewBrowserGoal: Report = withGoal(browserGoal.metrics);
export const overviewServerGoal: Report = withGoal(serverGoal.metrics);

/** A small project: the browser goal's conversion over fewer than 30 visitor-days. */
export const overviewLowSampleGoal: Report = withGoal(browserGoal.metrics.map((metric): Metric => metric.key === "conversion_rate"
  ? { ...metric, value: 0.25, numerator: 3, denominator: 12, low_sample: true }
  : metric));
