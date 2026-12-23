"use client";

import Link from "next/link";

import { useSubscription } from "@/lib/billing/billing-queries";
import { BILLING_TITLE, PLAN_TITLE, planHref } from "@/lib/billing/billing-routes";

import { KeepData } from "./keep-data";
import { NextPayment } from "./next-payment";
import { UsageView } from "./usage-view";

/**
 * «Потребление и подписка» (4-05 S8, R1): the usage for every role; the next
 * payment, «Сохранить данные» and the way to «Тариф и оплата» for an owner
 * only, so an admin or a viewer never sends `getSubscription`.
 */

export function BillingScreen({ organizationId }: { readonly organizationId: string }) {
  const { isOwner } = useSubscription(organizationId);
  return <div className="space-y-6">
    <header className="flex flex-col gap-2">
      <h1 className="text-2xl font-semibold">{BILLING_TITLE}</h1>
      {isOwner === true ? <Link href={planHref(organizationId)} className="self-start text-sm underline underline-offset-4">{PLAN_TITLE}</Link> : null}
    </header>
    <UsageView organizationId={organizationId} />
    <NextPayment organizationId={organizationId} />
    <KeepData organizationId={organizationId} />
  </div>;
}
