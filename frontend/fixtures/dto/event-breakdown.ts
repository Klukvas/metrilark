import type { components } from "@/lib/api/schema.gen";
import type { Report } from "@/lib/reports/types";

import { breakdown } from "./breakdown";

/**
 * The events screen is a breakdown by `name` (4-02 S1, G5: the corpus has no
 * such breakdown). Rows: the reserved `pageview`, a name from `listEventNames`
 * (`signup`) and a name outside the registry (`legacy_click`), then `(other)`.
 * Metrics are those of the shared `bd-path-truncated` case.
 */

type BreakdownRow = components["schemas"]["BreakdownRow"];

export const EVENT_NAME_IN_REGISTRY = "signup";
export const EVENT_NAME_OUTSIDE_REGISTRY = "legacy_click";

const template = breakdown.cases.find((item) => item.id === "bd-path-truncated")?.response;
const templateBreakdown = template?.data.breakdown;
if (!template || !templateBreakdown || templateBreakdown.rows.length < 3 || templateBreakdown.other === null) {
  throw new Error("The shared bd-path-truncated breakdown fixture is missing");
}

const NAMES = ["pageview", EVENT_NAME_IN_REGISTRY, EVENT_NAME_OUTSIDE_REGISTRY] as const;

export const eventBreakdown: Report = {
  ...template,
  data: {
    breakdown: {
      ...templateBreakdown, dimension: "name", scope: "event",
      rows: templateBreakdown.rows.slice(0, NAMES.length).map((row, index): BreakdownRow => ({ ...row, value: NAMES[index] ?? null })),
    },
  },
};
