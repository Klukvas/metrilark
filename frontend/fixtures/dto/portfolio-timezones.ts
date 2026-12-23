import type { Metric, Portfolio } from "@/lib/reports/types";

/**
 * `getPortfolioReport` for the card's preset test (4-02 S3, G5): a browser in
 * Europe/Kyiv at 2026-11-11T23:30:00Z asks «Сегодня» = 2026-11-12. Asia/Tokyo
 * is already 08:30 of the 12th, so its day is under way; America/Los_Angeles is
 * still at 15:30 of the 11th, so its actual interval is empty — zero counters
 * and null rates, as metrics.md «Портфель» says, not a fact about its traffic.
 */

export const PRESET_NOW = "2026-11-11T23:30:00Z";
const ORGANIZATION_ID = "org_01j3tw4000e00800000000005h";

type Project = Portfolio["projects"][number];

const counters = (visitors: number, pageviews: number, events: number): Metric[] => [
  { key: "visitors", unit: "visitor_days", value: visitors, basis: "daily_unique_sum", estimate: true, suppressed: false },
  { key: "pageviews", unit: "count", value: pageviews, estimate: false, suppressed: false },
  { key: "events", unit: "count", value: events, estimate: false, suppressed: false },
  { key: "server_events", unit: "count", value: 0, estimate: false, suppressed: false },
];

const tokyo: Project = {
  project_id: "prj_01j3tw4000e0080000000000a1",
  name: "Токио: магазин",
  domain: "tokyo.example.com",
  timezone: "Asia/Tokyo",
  collection: { status: "receiving", last_accepted_at: "2026-11-11T23:29:41Z", processed_until: "2026-11-11T23:29:10Z" },
  metrics: counters(412, 1290, 37),
  primary_goal_id: null,
  data_gaps: [],
};

const losAngeles = (projectId: string, name: string, metrics: Metric[]): Project => ({
  project_id: projectId,
  name,
  domain: "la.example.com",
  timezone: "America/Los_Angeles",
  collection: { status: "receiving", last_accepted_at: "2026-11-11T23:29:58Z", processed_until: "2026-11-11T23:29:10Z" },
  metrics,
  primary_goal_id: null,
  data_gaps: [],
});

const report = (day: string, projects: Project[], totals: Metric[], isIncomplete: boolean): Portfolio => ({
  version: 1,
  organization_id: ORGANIZATION_ID,
  environment: "production",
  period: { from: day, to: day, is_current_interval_incomplete: isIncomplete },
  generated_at: PRESET_NOW,
  freshness: { processed_until: "2026-11-11T23:29:10Z", is_complete: true },
  metrics_v: 1,
  projects,
  totals: { metrics: totals.map((metric) => metric.key === "visitors" ? { ...metric, basis: "project_daily_unique_sum" } : metric) },
});

/** Tokyo and Los Angeles for 2026-11-12: the day of Los Angeles has not started yet. */
export const tokyoAndLosAngeles = report("2026-11-12", [
  tokyo,
  losAngeles("prj_01j3tw4000e0080000000000a2", "Лос-Анджелес: блог", counters(0, 0, 0)),
], counters(412, 1290, 37), true);

/** Both projects in Los Angeles for 2026-11-11, the day before the preset: under way in both. */
export const losAngelesPreviousDay = report("2026-11-11", [
  losAngeles("prj_01j3tw4000e0080000000000a2", "Лос-Анджелес: блог", counters(96, 240, 12)),
  losAngeles("prj_01j3tw4000e0080000000000a3", "Лос-Анджелес: магазин", counters(51, 133, 4)),
], counters(147, 373, 16), true);
