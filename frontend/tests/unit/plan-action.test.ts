import { describe, expect, it } from "vitest";

import type { components } from "@/lib/api/schema.gen";
import { canCancelSubscription, planActionOf, purchasablePlans, type PlanAction } from "@/lib/billing/plan-action";

import { planCatalog, subscriptionOf } from "../../fixtures/dto/billing";

type Plan = components["schemas"]["Plan"];

function planOf(id: string): Plan {
  const plan = planCatalog.items.find((item) => item.id === id);
  if (plan === undefined) throw new Error(`plans-catalog has no plan ${id}`);
  return plan;
}

const actionOf = (caseId: string, planId: string, hasLiveCheckout = false): PlanAction =>
  planActionOf(subscriptionOf(caseId), planOf(planId), { plans: planCatalog.items, hasLiveCheckout });

describe("planActionOf", () => {
  it.each<readonly [string, string, boolean, PlanAction]>([
    ["sub-none-not-started", "paid_1m", false, { kind: "checkout" }],
    ["sub-none-trial-expired-kept", "paid_100k", false, { kind: "checkout" }],
    ["sub-trialing", "paid_5m", false, { kind: "checkout" }],
    ["sub-canceled", "paid_1m", false, { kind: "checkout" }],
    ["sub-pending-live-checkout", "paid_1m", true, { kind: "checkout" }],
    ["sub-pending-live-checkout", "paid_5m", true, { kind: "pendingOther", pendingPlanId: "paid_1m" }],
    // Without the return the screen cannot tell a live checkout from a stored payment: every plan waits for it (QA 4-05 M1).
    ["sub-pending-stored", "paid_100k", false, { kind: "awaitingPayment", pendingPlanId: "paid_100k" }],
    ["sub-pending-stored", "paid_1m", false, { kind: "awaitingPayment", pendingPlanId: "paid_100k" }],
    ["sub-pending-live-checkout", "paid_5m", false, { kind: "awaitingPayment", pendingPlanId: "paid_1m" }],
    ["sub-active", "paid_1m", false, { kind: "current" }],
    ["sub-active", "paid_5m", false, { kind: "change", direction: "upgrade" }],
    ["sub-active", "paid_100k", false, { kind: "change", direction: "downgrade" }],
    ["sub-active-cancel-at-period-end", "paid_1m", false, { kind: "resume" }],
    ["sub-active-cancel-at-period-end", "paid_10m", false, { kind: "change", direction: "upgrade" }],
    ["sub-active-scheduled-downgrade", "paid_5m", false, { kind: "keep" }],
    ["sub-active-scheduled-downgrade", "paid_1m", false, { kind: "scheduled" }],
    ["sub-active-scheduled-downgrade", "paid_10m", false, { kind: "change", direction: "upgrade" }],
    ["sub-active-scheduled-downgrade", "paid_100k", false, { kind: "change", direction: "downgrade" }],
    ["sub-past-due", "paid_1m", false, { kind: "current" }],
    ["sub-past-due", "paid_5m", false, { kind: "unavailable", reason: "past_due" }],
    ["sub-internal", "paid_1m", false, { kind: "unavailable", reason: "internal" }],
  ])("%s, %s (live checkout: %s) → %o", (caseId, planId, hasLiveCheckout, expected) => {
    expect(actionOf(caseId, planId, hasLiveCheckout)).toEqual(expected);
  });
});

describe("purchasablePlans", () => {
  it("keeps self-serve paid plans: trial starts with the first project, not by purchase", () => {
    const plans = [...planCatalog.items, { ...planOf("paid_10m"), id: "enterprise", self_serve: false }];
    expect(purchasablePlans(plans).map((plan) => plan.id)).toEqual(["paid_100k", "paid_1m", "paid_5m", "paid_10m"]);
  });
});

describe("canCancelSubscription", () => {
  it.each([
    ["sub-active", true],
    ["sub-active-scheduled-downgrade", true],
    ["sub-past-due", true],
    ["sub-active-cancel-at-period-end", false],
    ["sub-trialing", false],
    ["sub-pending-stored", false],
    ["sub-canceled", false],
    ["sub-internal", false],
  ] as const)("%s → %s", (caseId, expected) => {
    expect(canCancelSubscription(subscriptionOf(caseId))).toBe(expected);
  });
});
