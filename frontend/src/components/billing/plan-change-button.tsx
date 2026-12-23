"use client";

import { secondaryButtonClass } from "@/components/management/ui";
import type { components } from "@/lib/api/schema.gen";
import type { PlanAction } from "@/lib/billing/plan-action";
import { planDisplayName } from "@/lib/billing/plan-name";

import { KEEP_CURRENT_LABEL } from "./keep-current-plan";
import type { PlanChangeChoice } from "./plan-change-dialog";

/**
 * The catalog's plan change button (4-05 S5): what `planActionOf` offers for
 * a plan of an active subscription becomes a `changePlan` with its preview.
 * Checkout kinds are S6's; `current`, `scheduled` and `unavailable` have no
 * button. The button only names the change: the screen owns the dialog
 * (S8), because a change that succeeds changes the plan's action, and this
 * button may then be gone while its dialog still shows the outcome.
 */

type Plan = components["schemas"]["Plan"];

interface ChangeOffer {
  /** What `changePlan` gets: the plan, or `resume`. */
  readonly planId: string;
  readonly label: string;
}

export function changeOfferOf(plan: Plan, action: PlanAction): ChangeOffer | null {
  switch (action.kind) {
    case "change": return { planId: plan.id, label: action.direction === "upgrade" ? "Повысить до этого тарифа" : "Перейти на этот тариф" };
    case "resume": return { planId: "resume", label: "Возобновить" };
    case "keep": return { planId: plan.id, label: KEEP_CURRENT_LABEL };
    case "checkout": case "pendingOther": case "awaitingPayment": case "scheduled": case "current": case "unavailable": return null;
  }
}

export function PlanChangeButton({ plan, action, onChoose }: { readonly plan: Plan; readonly action: PlanAction; readonly onChoose: (choice: PlanChangeChoice) => void }) {
  const offer = changeOfferOf(plan, action);
  if (offer === null) return null;
  const title = `${offer.label}: ${planDisplayName(plan)}`;
  const choose = () => onChoose({ planId: offer.planId, title, ...(action.kind === "keep" ? { confirmLabel: KEEP_CURRENT_LABEL } : {}) });
  return <button type="button" className={secondaryButtonClass} aria-label={title} onClick={choose}>{offer.label}</button>;
}
