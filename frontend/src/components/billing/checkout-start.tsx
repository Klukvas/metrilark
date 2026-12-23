"use client";

import { ActionFeedback, primaryButtonClass } from "@/components/management/ui";
import type { components } from "@/lib/api/schema.gen";
import type { CheckoutNavigation } from "@/lib/billing/checkout-navigation";
import { planDisplayName } from "@/lib/billing/plan-name";
import type { ProviderOrigin } from "@/lib/billing/provider-origins";

import { PAYMENT_OFF_TEXT, REFUSED_TEXT, useCheckoutLeave, type CheckoutLeave } from "./use-checkout-leave";

/**
 * «Выбрать тариф» (the name is the card's title; the accessible name has it) (4-05 S6): `createCheckout`, then the provider's page —
 * only its checked `href`. A refused address stays on the screen as an error
 * and nothing is opened.
 */

type Plan = components["schemas"]["Plan"];

export interface CheckoutProps {
  readonly organizationId: string;
  /** From the server (`METRILARK_BILLING_PROVIDER_ORIGINS`); null when it is not configured. */
  readonly origins: readonly ProviderOrigin[] | null;
  readonly navigation?: CheckoutNavigation;
}

export function CheckoutFeedback({ leave }: { readonly leave: CheckoutLeave }) {
  return <>
    <ActionFeedback action={leave.action} operation="createCheckout" />
    {leave.refusal === null ? null : <p role="alert" className="rounded-control border border-danger bg-danger-subtle p-3 text-sm">{REFUSED_TEXT}</p>}
    {leave.isAvailable ? null : <p className="text-sm text-text-secondary">{PAYMENT_OFF_TEXT}</p>}
  </>;
}

export function CheckoutStart({ organizationId, origins, navigation, plan }: CheckoutProps & { readonly plan: Plan }) {
  const leave = useCheckoutLeave(organizationId, origins, navigation);
  const { action } = leave;
  return <div className="flex flex-col gap-2">
    <button type="button" className={primaryButtonClass} disabled={!leave.isAvailable || action.pending || action.remaining > 0} aria-label={`Выбрать тариф ${planDisplayName(plan)}`} onClick={() => leave.pay(plan.id)}>
      Выбрать тариф
    </button>
    <CheckoutFeedback leave={leave} />
  </div>;
}
