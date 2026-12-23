"use client";

import { useId } from "react";

import { DataBlock } from "@/components/reports/data-block";
import type { components } from "@/lib/api/schema.gen";
import { formatMoney, utcDate } from "@/lib/billing/billing-format";
import { useSubscription } from "@/lib/billing/billing-queries";

/**
 * The next payment, its price and currency — for an owner only (решение
 * координатора 2026-12-10, Q-8). For an admin, a viewer or a role still
 * loading the block is not rendered and `getSubscription` is not sent.
 */

type Subscription = components["schemas"]["Subscription"];

export const PAYMENT_FAILED_TEXT = "Последний платёж не прошёл. Подробности и что можно сделать сейчас — на странице «Тариф и оплата».";

function NoPaymentText({ subscription }: { readonly subscription: Subscription }) {
  if (subscription.cancel_at_period_end) return <p>Подписка не продлится: платежей больше не будет.</p>;
  if (subscription.state === "trialing" || subscription.state === "none") return <p>Подписки нет — платежей нет.</p>;
  // «Не запланирован» next to a failed payment contradicts it. No second button: the message above has the way on.
  if (subscription.state === "past_due") return <p>{PAYMENT_FAILED_TEXT}</p>;
  if (subscription.state === "canceled") return <p>Подписка закончилась — платежей нет.</p>;
  return <p>Платёж не запланирован.</p>;
}

export function PaymentDetails({ subscription }: { readonly subscription: Subscription }) {
  if (subscription.next_payment_at === null || subscription.next_payment_at === undefined) return <NoPaymentText subscription={subscription} />;
  return <dl className="grid gap-2 text-sm sm:grid-cols-2">
    <div><dt className="text-xs text-text-secondary">Следующий платёж</dt><dd className="tabular-nums">{utcDate(subscription.next_payment_at)}</dd></div>
    <div><dt className="text-xs text-text-secondary">Сумма</dt><dd className="tabular-nums">{subscription.price ? formatMoney(subscription.price) : "Цена уточняется"}</dd></div>
  </dl>;
}

export function NextPayment({ organizationId }: { readonly organizationId: string }) {
  const titleId = useId();
  const { isOwner, query } = useSubscription(organizationId);
  if (isOwner !== true) return null;
  return <section className="report-panel" aria-labelledby={titleId}>
    <h2 id={titleId} className="report-heading">Оплата</h2>
    <DataBlock query={query} loading={{ kind: "diagnostics", label: "Загрузка оплаты" }} isEmpty={() => false} render={(subscription) => <PaymentDetails subscription={subscription} />} />
  </section>;
}
