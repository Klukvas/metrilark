import type { components } from "@/lib/api/schema.gen";
import type { Report } from "@/lib/reports/types";

import { HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { breakdownByDimension } from "./breakdown-dimensions";

/**
 * Breakdowns whose values are the shared hostile strings of ingestion
 * (stage-4-screens.md, S-7): one row per string, for every dimension that
 * carries free text from the site — path, campaign, source and a property.
 * The screens must show each value literally and create nothing from it.
 */

type BreakdownRow = components["schemas"]["BreakdownRow"];

export const HOSTILE_DIMENSIONS = ["path", "utm_campaign", "referrer_source", "prop:plan"] as const;

const template = breakdownByDimension.get("referrer_source");
const templateRow = template?.data.breakdown?.rows[0];
if (!template || !templateRow) throw new Error("The shared referrer_source breakdown fixture is missing");
const base: Report = template;
const baseRow: BreakdownRow = templateRow;

function hostileBreakdown(dimension: string): Report {
  return {
    ...base,
    data: {
      breakdown: {
        dimension, scope: dimension === "path" || dimension.startsWith("prop:") ? "event" : "visit", limit: 10, truncated: false, daily_tail_folded: false, other: null,
        rows: HOSTILE_STRINGS.map((hostile) => ({ ...baseRow, value: hostile.value })),
      },
    },
  };
}

export const hostileBreakdowns: ReadonlyMap<string, Report> = new Map(HOSTILE_DIMENSIONS.map((dimension) => [dimension, hostileBreakdown(dimension)]));
