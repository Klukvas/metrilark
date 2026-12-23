import type { AllowedPeriod } from "@/lib/api/error-details";
import type { PeriodUnavailableCode } from "@/lib/reports/report-failure";

/** One report's 422 about the period: why, and the period it would answer for, if any. */
export interface PeriodRefusal {
  readonly code: PeriodUnavailableCode;
  readonly allowedPeriod: AllowedPeriod | null;
}

function intersect(periods: readonly AllowedPeriod[]): AllowedPeriod | null {
  const [first, ...rest] = periods;
  if (first === undefined) return null;
  const common = rest.reduce<AllowedPeriod>((acc, period) => ({
    from: period.from > acc.from ? period.from : acc.from,
    to: period.to < acc.to ? period.to : acc.to,
    max_days: Math.min(period.max_days, acc.max_days),
  }), first);
  // ISO dates compare as strings.
  return common.from <= common.to ? common : null;
}

/**
 * What a screen says once when several of its reports refuse the period
 * (QA 4-01, MAJOR-2): the one period every refusing report allows, or no
 * offer when one of them allows none or their periods do not overlap.
 */
export function combinePeriodRefusals(refusals: readonly PeriodRefusal[]): PeriodRefusal | null {
  const [first] = refusals;
  if (first === undefined) return null;
  const allowed = refusals.map((refusal) => refusal.allowedPeriod);
  const allowedPeriod = allowed.every((period): period is AllowedPeriod => period !== null) ? intersect(allowed) : null;
  // Without an offer, the explanation comes from a report that has none of its own, when there is one.
  const explained = allowedPeriod === null ? refusals.find((refusal) => refusal.allowedPeriod === null) ?? first : first;
  return { code: explained.code, allowedPeriod };
}
