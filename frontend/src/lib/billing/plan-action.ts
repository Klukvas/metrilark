import type { components } from "@/lib/api/schema.gen";

/**
 * What the subscription screen offers for each plan of the catalog (4-05 S4),
 * by the rules of `createCheckout` and `changePlan` (OpenAPI; 4-04 S9). The
 * server still decides: a button shown here may get 409 `invalid_state`, and
 * the screen says so. A live checkout is not part of `Subscription`, so the
 * caller says whether the organization has one (S6 knows it).
 */

type Schemas = components["schemas"];
type Subscription = Schemas["Subscription"];
type Plan = Schemas["Plan"];

export type PlanAction =
  /** Pay for this plan (`createCheckout`); for the plan of a live checkout it returns that same checkout. */
  | { readonly kind: "checkout" }
  /** A live checkout of another plan: «Продолжить оплату» or «Оплатить выбранный» (A2-5, A2-13). */
  | { readonly kind: "pendingOther"; readonly pendingPlanId: string }
  /** Another plan of an active subscription (`changePlan`; an upgrade needs the password). */
  | { readonly kind: "change"; readonly direction: "upgrade" | "downgrade" }
  /** The plan in force, cancelled at the period end: «Возобновить». */
  | { readonly kind: "resume" }
  /** The plan in force with a downgrade scheduled: «Оставить текущий тариф», no password. */
  | { readonly kind: "keep" }
  /** The downgrade already scheduled to this plan. */
  | { readonly kind: "scheduled" }
  /** The plan in force, nothing to do. */
  | { readonly kind: "current" }
  /**
   * `pending` without the return from the provider: a live checkout and a
   * payment the provider took look the same here, so every plan waits for
   * the payment of `pendingPlanId` (QA 4-05 M1). «Продолжить оплату» of the
   * subscription asks `createCheckout` for that plan: the live checkout
   * comes back, a stored payment answers 409.
   */
  | { readonly kind: "awaitingPayment"; readonly pendingPlanId: string | null }
  /** Nothing can be bought or changed now. */
  | { readonly kind: "unavailable"; readonly reason: "past_due" | "internal" };

export interface PlanActionContext {
  /** The whole catalog: the direction of a change compares included volumes. */
  readonly plans: readonly Plan[];
  /** The organization has a live `pending` checkout (`getCheckout`); without one `pending` is stored. */
  readonly hasLiveCheckout: boolean;
}

const hasValue = (value: string | null | undefined): value is string => value !== null && value !== undefined;

/** The catalog a customer chooses from: self-serve paid plans; trial starts with the first project, not by purchase. */
export const purchasablePlans = (plans: readonly Plan[]): readonly Plan[] => plans.filter((plan) => plan.self_serve && plan.id !== "trial");

function activeAction(subscription: Subscription, plan: Plan, plans: readonly Plan[]): PlanAction {
  if (plan.id === subscription.plan_id) {
    if (hasValue(subscription.scheduled_plan_id)) return { kind: "keep" };
    return subscription.cancel_at_period_end ? { kind: "resume" } : { kind: "current" };
  }
  if (plan.id === subscription.scheduled_plan_id) return { kind: "scheduled" };
  const current = plans.find((item) => item.id === subscription.plan_id);
  return { kind: "change", direction: current === undefined || plan.included_events > current.included_events ? "upgrade" : "downgrade" };
}

function pendingAction(subscription: Subscription, plan: Plan, hasLiveCheckout: boolean): PlanAction {
  if (!hasLiveCheckout) return { kind: "awaitingPayment", pendingPlanId: subscription.plan_id ?? null };
  if (!hasValue(subscription.plan_id) || subscription.plan_id === plan.id) return { kind: "checkout" };
  return { kind: "pendingOther", pendingPlanId: subscription.plan_id };
}

export function planActionOf(subscription: Subscription, plan: Plan, { plans, hasLiveCheckout }: PlanActionContext): PlanAction {
  switch (subscription.state) {
    case "none": case "trialing": case "canceled":
      return { kind: "checkout" };
    case "pending":
      return pendingAction(subscription, plan, hasLiveCheckout);
    case "active":
      return activeAction(subscription, plan, plans);
    case "past_due":
      return plan.id === subscription.plan_id ? { kind: "current" } : { kind: "unavailable", reason: "past_due" };
    case "internal":
      return { kind: "unavailable", reason: "internal" };
  }
}

/** «Отменить подписку» (`changePlan` `cancel`, with the password): active and not yet cancelled, or past due. */
export const canCancelSubscription = (subscription: Subscription): boolean =>
  (subscription.state === "active" && !subscription.cancel_at_period_end) || subscription.state === "past_due";
