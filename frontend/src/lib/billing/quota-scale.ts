import type { components } from "@/lib/api/schema.gen";

type Usage = components["schemas"]["Usage"];

/**
 * The quota scale of the usage screen, by the same rule as admission control
 * and the quota letters (ADR-0004 п. 11; находки Q-10, A2-21;
 * `docs/contracts/fixtures/vectors/quota_thresholds.json`):
 * - a mark is `floor(included × pct / 100) + credits`, reached at
 *   `billable ≥ mark`;
 * - a paid plan has marks 50, 80 and 100 %, a trial only 80 and 100 %;
 * - the stop point on the scale is `stop_point_events + credits`, and its
 *   percent comes from the plan (trial 100, paid 120, trusted server 150),
 *   never from a constant in the text.
 * Whether ingestion has stopped is deliberately not part of the result: only
 * `Usage.stop_state` says so, the client never infers it from the counters.
 */

export type PlanKind = "trial" | "paid";
export type QuotaPercent = 50 | 80 | 100;
export type QuotaLevel = "none" | `${QuotaPercent}`;

export interface QuotaInput {
  readonly kind: PlanKind;
  readonly included: number;
  readonly stopPointEvents: number;
  readonly credits: number;
  readonly billable: number;
}

export interface QuotaScale {
  readonly marks: Readonly<Partial<Record<QuotaPercent, number>>>;
  readonly stopMark: number;
  /** The stop point as a percent of the included volume, for the label. */
  readonly stopPercent: number;
  readonly level: QuotaLevel;
}

const PERCENTS: Readonly<Record<PlanKind, readonly QuotaPercent[]>> = { trial: [80, 100], paid: [50, 80, 100] };

export function markOf(included: number, percent: number, credits: number): number {
  return Math.floor((included * percent) / 100) + credits;
}

/** `points` (a stop point) as a whole percent of `included`. */
export function stopPercentOf(points: number, included: number): number {
  return Math.round((points * 100) / included);
}

export function quotaScale({ kind, included, stopPointEvents, credits, billable }: QuotaInput): QuotaScale {
  const entries = PERCENTS[kind].map((percent) => [percent, markOf(included, percent, credits)] as const);
  const highest = entries.filter(([, mark]) => billable >= mark).at(-1)?.[0];
  return {
    marks: Object.fromEntries(entries),
    stopMark: stopPointEvents + credits,
    stopPercent: stopPercentOf(stopPointEvents, included),
    level: highest === undefined ? "none" : (`${highest}` as const),
  };
}

/**
 * The scale of a `Usage` response, or null when there is none to draw: no
 * window (no subscription or trial right now) or a plan without a quota
 * (`internal`, numeric fields null). A trial window — also the window of a
 * `pending` checkout — gets the trial marks; a calendar month the paid ones.
 */
export function quotaScaleOf(usage: Usage): QuotaScale | null {
  const { window, plan } = usage;
  if (window === null || plan === null) return null;
  const { included_events: included, stop_point_events: stopPointEvents } = plan;
  if (included === null || stopPointEvents === null || included <= 0) return null;
  const kind: PlanKind = window.kind === "trial" ? "trial" : "paid";
  return quotaScale({ kind, included, stopPointEvents, credits: usage.credits, billable: usage.counts.billable });
}
