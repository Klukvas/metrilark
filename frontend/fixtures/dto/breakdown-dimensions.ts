import type { Report } from "@/lib/reports/types";

import { breakdown } from "./breakdown";

/**
 * Breakdowns by dimension for the detailed reports and report cards. The visit
 * dimensions (device_type, browser, os, entry_path, exit_path, referrer_source
 * with a `null` row) come from the shared `breakdown.json` (4-01 S0); only the
 * property breakdown, which the corpus lacks, is local.
 */

/** Where the corpus has two cases for one dimension, the one with a `null` row wins. */
const PREFERRED_CASE: Readonly<Record<string, string>> = { referrer_source: "bd-referrer-source-direct" };

function contractBreakdowns(): ReadonlyMap<string, Report> {
  const byDimension = new Map<string, Report>();
  for (const item of breakdown.cases) {
    const dimension = item.response.data.breakdown?.dimension;
    if (dimension === undefined) continue;
    const preferred = PREFERRED_CASE[dimension];
    if (!byDimension.has(dimension) || preferred === item.id) byDimension.set(dimension, item.response);
  }
  return byDimension;
}

const template = breakdown.cases.find((item) => item.id === "bd-referrer-source-direct")?.response;
const templateRows = template?.data.breakdown?.rows ?? [];
if (!template || templateRows.length < 2) throw new Error("The shared referrer_source breakdown fixture is missing");

/** `prop:plan`: an event-level property with a row of events that did not carry it (`null` — «Не указано»). */
export const propertyBreakdown: Report = {
  ...template,
  data: {
    breakdown: {
      dimension: "prop:plan", scope: "event", limit: 10, truncated: false, daily_tail_folded: false, other: null,
      rows: templateRows.slice(0, 3).map((row, index) => ({ ...row, value: ["pro", null, "free"][index] ?? null })),
    },
  },
};

export const breakdownByDimension: ReadonlyMap<string, Report> = new Map([...contractBreakdowns(), ["prop:plan", propertyBreakdown]]);
