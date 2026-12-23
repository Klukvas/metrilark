"use client";

import { primaryButtonClass } from "@/components/management/ui";

import { CheckoutFeedback, type CheckoutProps } from "./checkout-start";
import { useCheckoutLeave } from "./use-checkout-leave";

/**
 * «Продолжить оплату» of a `pending` subscription the owner did not return to
 * (QA 4-05 M1): `createCheckout` for the same plan returns the live checkout
 * (`create-same-plan-live`, no new provider session, the limit is not spent),
 * whose page is opened through the same https and host check. A payment the
 * provider already took answers 409 `invalid_state`, and the screen says so.
 */

export function ContinuePayment({ planId, ...props }: CheckoutProps & { readonly planId: string }) {
  const leave = useCheckoutLeave(props.organizationId, props.origins, props.navigation);
  const { action } = leave;
  return <div className="flex flex-col gap-2">
    <button type="button" className={`${primaryButtonClass} self-start`} disabled={!leave.isAvailable || action.pending || action.remaining > 0} onClick={() => leave.pay(planId)}>
      Продолжить оплату
    </button>
    <CheckoutFeedback leave={leave} />
  </div>;
}
