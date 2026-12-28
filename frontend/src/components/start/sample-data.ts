import type { FunnelBars } from "@/components/funnels/funnel-bars";
import type { SeriesPoint } from "@/lib/reports/chart-geometry";
import type { Metric, Schemas } from "@/lib/reports/types";
import { formatDayRange } from "@/lib/time/format";
import type { ComponentProps } from "react";

/** Made-up numbers for the pictures of the start page; they agree with each other the way a real project's would. */

type Breakdown = Schemas["BreakdownResult"];
type FunnelSteps = ComponentProps<typeof FunnelBars>["steps"];

// Four whole weeks beside four whole weeks: weekends fall on weekends.
const DAILY_PAGEVIEWS = [437, 468, 481, 455, 402, 279, 268, 463, 495, 512, 547, 438, 301, 287, 489, 521, 538, 506, 449, 318, 296, 507, 559, 584, 541, 476, 329, 312] as const;
const PREVIOUS_DAILY_PAGEVIEWS = [398, 421, 432, 409, 362, 247, 231, 411, 438, 446, 427, 371, 252, 240, 423, 451, 459, 433, 384, 263, 249, 436, 462, 471, 448, 392, 271, 258] as const;

const sum = (values: readonly number[]): number => values.reduce((total, value) => total + value, 0);
const relativeChange = (current: number, previous: number): number => (current - previous) / previous;

const DAY_MS = 24 * 60 * 60 * 1000;
const FIRST_DAY = Date.UTC(2026, 9, 5);
const dayStart = (index: number): string => new Date(FIRST_DAY + index * DAY_MS).toISOString();

export const SAMPLE_PERIOD = formatDayRange("2026-10-05", "2026-11-01");
export const SAMPLE_POINTS: readonly SeriesPoint[] = DAILY_PAGEVIEWS.map((value, index) => ({
  start: dayStart(index), end: dayStart(index + 1), value, previous: PREVIOUS_DAILY_PAGEVIEWS[index] ?? null, incomplete: false,
}));

function metric(key: Metric["key"], unit: Metric["unit"], value: number, change?: number): Metric {
  return {
    key, unit, value, estimate: false, suppressed: false,
    ...(change === undefined ? {} : { change, change_kind: unit === "fraction" ? "absolute" as const : "relative" as const }),
  };
}

const PAGEVIEWS = sum(DAILY_PAGEVIEWS);

export const SAMPLE_METRICS: readonly Metric[] = [
  metric("visitors", "visitor_days", 5742, relativeChange(5742, 5037)),
  metric("visits", "count", 7018, relativeChange(7018, 6102)),
  metric("pageviews", "count", PAGEVIEWS, relativeChange(PAGEVIEWS, sum(PREVIOUS_DAILY_PAGEVIEWS))),
  metric("bounce_rate", "fraction", 0.432, -0.018),
];

function breakdown(dimension: string, scope: Breakdown["scope"], key: "visitors" | "pageviews" | "events", rows: readonly (readonly [value: string | null, count: number])[], other?: number): Breakdown {
  const metrics = (value: number) => [metric(key, key === "visitors" ? "visitor_days" : "count", value)];
  return {
    dimension, scope, limit: rows.length, truncated: false, daily_tail_folded: false,
    rows: rows.map(([value, count]) => ({ value, metrics: metrics(count) })),
    other: other === undefined ? null : { value: "(other)", metrics: metrics(other) },
  };
}

export const SAMPLE_SOURCES = breakdown("referrer_source", "visit", "visitors", [[null, 1960], ["Google", 1884], ["Telegram", 797], ["GitHub", 372], ["news.example.org", 89]], 640);
export const SAMPLE_PAGES = breakdown("path", "event", "pageviews", [["/", 4512], ["/pricing", 2168], ["/blog", 1764], ["/docs/start", 1398], ["/signup", 1042]], 1374);
export const SAMPLE_EVENTS = breakdown("name", "event", "events", [["signup_started", 688], ["signup_completed", 416], ["order_paid", 74], ["order_refunded", 3]]);
export const SERVER_EVENTS: ReadonlySet<string> = new Set(["order_paid", "order_refunded"]);

export const SAMPLE_GOALS: readonly { readonly name: string; readonly events: number; readonly conversion: number | null }[] = [
  { name: "Регистрация", events: 416, conversion: 0.071 },
  // The server knows no visitor, so its goals have no conversion (metrics.md, «Цели и конверсия»).
  { name: "Оплата заказа", events: 74, conversion: null },
];

export const SAMPLE_FUNNEL_STEPS: FunnelSteps = [
  { index: 1, match: { type: "pageview", path: "/pricing" }, visitors: 1684 },
  { index: 2, match: { type: "pageview", path: "/signup" }, visitors: 702, dropoff: 982 },
  { index: 3, match: { type: "event", name: "signup_started" }, visitors: 561, dropoff: 141 },
  { index: 4, match: { type: "event", name: "signup_completed" }, visitors: 388, dropoff: 173 },
];
