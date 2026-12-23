"use client";

import type { components } from "@/lib/api/schema.gen";
import { useCheckoutStatus, usePlans } from "@/lib/billing/billing-queries";
import type { PlanAction } from "@/lib/billing/plan-action";
import { planNameById } from "@/lib/billing/plan-name";

import { CheckoutStart, type CheckoutProps } from "./checkout-start";
import { CheckoutStatus } from "./checkout-status";
import { ContinuePayment } from "./continue-payment";
import { PendingOtherPlan } from "./pending-other-plan";
import { SubscriptionView, type SubscriptionActionSlots } from "./subscription-view";

/**
 * The subscription section with payment (4-05 S6): the checkout the owner
 * returned from (`?checkout=`) and the catalog's checkout buttons. While
 * that checkout is `pending` it is the live checkout of the `pending` view
 * (S4 `liveCheckout`), and the catalog offers «Продолжить оплату» /
 * «Оплатить выбранный» for other plans; once settled its status is shown
 * above the subscription. Without the return a `pending` subscription offers
 * «Продолжить оплату» (QA 4-05 M1). Plan change buttons (S5) come in
 * `renderPlanAction`.
 */

type Plan = components["schemas"]["Plan"];

export function CheckoutPlanAction({ plan, action, ...props }: CheckoutProps & { readonly plan: Plan; readonly action: PlanAction }) {
  const plans = usePlans().data?.items;
  if (action.kind === "checkout") return <CheckoutStart plan={plan} {...props} />;
  if (action.kind !== "pendingOther") return null;
  const pendingName = planNameById(plans, action.pendingPlanId);
  return <PendingOtherPlan plan={plan} pendingPlanId={action.pendingPlanId} pendingPlanName={pendingName} {...props} />;
}

export function SubscriptionCheckout({ organizationId, origins, navigation, checkoutId, ...slots }: CheckoutProps & Omit<SubscriptionActionSlots, "liveCheckout"> & {
  /** `?checkout=` of the return address, or null. */
  readonly checkoutId: string | null;
}) {
  const checkoutProps: CheckoutProps = { organizationId, origins, ...(navigation === undefined ? {} : { navigation }) };
  const isLive = useCheckoutStatus(organizationId, checkoutId).query.data?.state === "pending";
  const status = checkoutId === null ? null : <CheckoutStatus checkoutId={checkoutId} {...checkoutProps} />;
  const { renderPlanAction } = slots;
  return <div className="flex flex-col gap-4">
    {isLive ? null : status}
    <SubscriptionView organizationId={organizationId} {...slots} {...(isLive ? { liveCheckout: status } : {})}
      renderContinuePayment={(planId) => <ContinuePayment planId={planId} {...checkoutProps} />}
      renderPlanAction={(plan, action) => <>
        <CheckoutPlanAction plan={plan} action={action} {...checkoutProps} />
        {renderPlanAction?.(plan, action)}
      </>} />
  </div>;
}
