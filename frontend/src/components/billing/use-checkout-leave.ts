"use client";

import { useState } from "react";

import type { components } from "@/lib/api/schema.gen";

import { createCheckout, usePaymentIntents } from "@/lib/billing/billing-actions";
import { browserNavigation, leaveForCheckout, type CheckoutNavigation } from "@/lib/billing/checkout-navigation";
import type { CheckoutRefusal } from "@/lib/billing/checkout-url";
import type { ProviderOrigin } from "@/lib/billing/provider-origins";
import { usePaymentAction, type PaymentAction } from "@/lib/billing/use-payment-action";
import { useServices } from "@/lib/services";

/**
 * Pay for a plan and leave for the provider (4-05 S6): one `createCheckout`
 * at a time with its Idempotency-Key kept while the request may be repeated,
 * then the checked redirect. The same plan with a live checkout returns that
 * checkout (`create-same-plan-live`), another plan expires it.
 */

type Checkout = components["schemas"]["Checkout"];

export interface CheckoutLeave {
  readonly action: PaymentAction;
  /** Why the checkout page was not opened, if it was refused. */
  readonly refusal: CheckoutRefusal | null;
  /** Null origins: the server could not configure them, so payment is off. */
  readonly isAvailable: boolean;
  readonly pay: (planId: string) => void;
  /** Opens a live checkout's page again, through the same check. */
  readonly reopen: (checkout: Checkout) => void;
}

export function useCheckoutLeave(organizationId: string, origins: readonly ProviderOrigin[] | null, navigation: CheckoutNavigation = browserNavigation): CheckoutLeave {
  const services = useServices();
  const intents = usePaymentIntents();
  const action = usePaymentAction();
  const [refusal, setRefusal] = useState<CheckoutRefusal | null>(null);
  const pay = (planId: string) => {
    if (origins === null) return;
    setRefusal(null);
    void action.run(async () => {
      const checkout = await createCheckout(services, intents, organizationId, planId);
      setRefusal(leaveForCheckout(checkout, origins, navigation));
    });
  };
  const reopen = (checkout: Checkout) => {
    if (origins !== null) setRefusal(leaveForCheckout(checkout, origins, navigation));
  };
  return { action, refusal, isAvailable: origins !== null, pay, reopen };
}

export const REFUSED_TEXT = "Адрес страницы оплаты не прошёл проверку, переход отменён. Повторите позже или напишите в поддержку.";
export const PAYMENT_OFF_TEXT = "Оплата сейчас недоступна: страница оплаты не настроена.";
