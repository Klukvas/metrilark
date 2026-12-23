"use client";

import { primaryButtonClass, secondaryButtonClass } from "@/components/management/ui";
import type { components } from "@/lib/api/schema.gen";
import { planDisplayName } from "@/lib/billing/plan-name";

import { CheckoutFeedback, type CheckoutProps } from "./checkout-start";
import { useCheckoutLeave } from "./use-checkout-leave";

/**
 * A live payment of another plan is not finished (A2-5, A2-13; 4-05 S6):
 * «Продолжить оплату» asks for that plan again and gets the same checkout
 * (`create-same-plan-live`, the limit is not spent); «Оплатить выбранный»
 * starts the chosen plan, and the server expires the old checkout.
 */

type Plan = components["schemas"]["Plan"];

export function PendingOtherPlan({ organizationId, origins, navigation, plan, pendingPlanId, pendingPlanName }: CheckoutProps & {
  readonly plan: Plan;
  readonly pendingPlanId: string;
  readonly pendingPlanName: string;
}) {
  const leave = useCheckoutLeave(organizationId, origins, navigation);
  const isBlocked = !leave.isAvailable || leave.action.pending || leave.action.remaining > 0;
  return <div className="flex flex-col gap-2 text-sm">
    <p>Оплата другого тарифа не завершена: {pendingPlanName}.</p>
    <div className="flex flex-wrap gap-2">
      <button type="button" className={secondaryButtonClass} disabled={isBlocked} onClick={() => leave.pay(pendingPlanId)}>Продолжить оплату</button>
      <button type="button" className={primaryButtonClass} disabled={isBlocked} aria-label={`Оплатить выбранный: ${planDisplayName(plan)}`} onClick={() => leave.pay(plan.id)}>Оплатить выбранный</button>
    </div>
    <CheckoutFeedback leave={leave} />
  </div>;
}
