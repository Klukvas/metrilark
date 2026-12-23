import { formatCount } from "@/lib/billing/billing-format";

/**
 * How a customer reads a plan. The API's `plan.name` is the internal id
 * (`paid_100k`, `trial`), so the name is made from what the plan itself says —
 * its monthly allowance — and an unknown plan is never shown by its id.
 */

export interface PlanFacts {
  readonly id: string;
  /** Null for the operator's `internal` plan, which has no allowance. */
  readonly included_events?: number | null | undefined;
}

export const TRIAL_PLAN_NAME = "Пробный период";
export const INTERNAL_PLAN_NAME = "Служебный тариф";
/** When neither the id nor the allowance says anything the customer can read. */
export const UNKNOWN_PLAN_NAME = "Тариф";

const TRIAL_PLAN_ID = "trial";
const INTERNAL_PLAN_ID = "internal";
const THOUSAND = 1_000;
const MILLION = 1_000_000;

const oneDecimal = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 1 });

/** 100 000 → «100 тыс.», 1 000 000 → «1 млн», 1 500 000 → «1,5 млн»; what does not round to those stays in full. */
export function compactEventCount(value: number): string {
  if (value >= MILLION && value % (MILLION / 10) === 0) return `${oneDecimal.format(value / MILLION)} млн`;
  if (value >= THOUSAND && value < MILLION && value % THOUSAND === 0) return `${formatCount(value / THOUSAND)} тыс.`;
  return formatCount(value);
}

export function planDisplayName(plan: PlanFacts): string {
  if (plan.id === TRIAL_PLAN_ID) return TRIAL_PLAN_NAME;
  if (plan.id === INTERNAL_PLAN_ID) return INTERNAL_PLAN_NAME;
  if (typeof plan.included_events === "number" && plan.included_events > 0) return `${compactEventCount(plan.included_events)} событий в месяц`;
  return UNKNOWN_PLAN_NAME;
}

/** The name of a plan known only by its id: from the catalog when it lists it, otherwise from the id's own meaning. */
export function planNameById(plans: readonly PlanFacts[] | undefined, planId: string): string {
  return planDisplayName(plans?.find((item) => item.id === planId) ?? { id: planId });
}
