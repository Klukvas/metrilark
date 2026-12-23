"use client";

import Link from "next/link";
import { useState } from "react";

import { useSubscription } from "@/lib/billing/billing-queries";
import { BILLING_TITLE, billingHref, PLAN_TITLE } from "@/lib/billing/billing-routes";
import { KIND_TITLE } from "@/lib/billing/plan-change-text";
import type { ProviderOrigin } from "@/lib/billing/provider-origins";

import { keepCurrentChoice } from "./keep-current-plan";
import { PlanChangeButton } from "./plan-change-button";
import { PlanChangeDialog, type PlanChangeChoice } from "./plan-change-dialog";
import { SubscriptionCheckout } from "./subscription-checkout";

/**
 * «Тариф и оплата» (4-05 S8, R1): the subscription with its catalog, the
 * checkout (S6) and the plan change dialog (S5). The screen keeps the one
 * open dialog: a change that succeeds changes the subscription, and with it
 * the button that opened the dialog may disappear while the dialog still
 * shows the outcome. The subscription's own buttons — «Возобновить»,
 * «Отменить подписку», «Оставить текущий тариф» — open the same dialog.
 */

export interface PlanScreenProps {
  readonly organizationId: string;
  /** Null when `METRILARK_BILLING_PROVIDER_ORIGINS` is not configured: payment is off. */
  readonly origins: readonly ProviderOrigin[] | null;
  /** `?checkout=` of the return from the provider, or null. */
  readonly checkoutId: string | null;
}

export function PlanScreen({ organizationId, origins, checkoutId }: PlanScreenProps) {
  const [choice, setChoice] = useState<PlanChangeChoice | null>(null);
  const currentPlanId = useSubscription(organizationId).query.data?.plan_id;
  return <div className="space-y-6">
    <header className="flex flex-col gap-2">
      <h1 className="text-2xl font-semibold">{PLAN_TITLE}</h1>
      <Link href={billingHref(organizationId)} className="self-start text-sm underline underline-offset-4">{BILLING_TITLE}</Link>
    </header>
    <SubscriptionCheckout organizationId={organizationId} origins={origins} checkoutId={checkoutId}
      onResume={() => setChoice({ planId: "resume", title: KIND_TITLE.resume })}
      onCancel={() => setChoice({ planId: "cancel", title: KIND_TITLE.cancel })}
      {...(typeof currentPlanId === "string" ? { onKeepCurrent: () => setChoice(keepCurrentChoice(currentPlanId)) } : {})}
      renderPlanAction={(plan, action) => <PlanChangeButton plan={plan} action={action} onChoose={setChoice} />} />
    {choice === null ? null : <PlanChangeDialog organizationId={organizationId} {...choice} onClose={() => setChoice(null)} />}
  </div>;
}
