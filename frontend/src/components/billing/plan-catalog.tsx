"use client";

import { useId, type ReactNode } from "react";

import { DataBlock } from "@/components/reports/data-block";
import type { components } from "@/lib/api/schema.gen";
import { formatCount, formatMoney, utcDate } from "@/lib/billing/billing-format";
import { usePlans } from "@/lib/billing/billing-queries";
import { planActionOf, purchasablePlans, type PlanAction } from "@/lib/billing/plan-action";
import { planDisplayName, planNameById } from "@/lib/billing/plan-name";
import { stopPercentOf } from "@/lib/billing/quota-scale";

/**
 * The plan catalog of the subscription screen (`listPlans`): self-serve paid
 * plans with their volume, stop point and price — «Цена уточняется» while the
 * provider has none (O-5). What each plan offers comes from `planActionOf`;
 * the buttons themselves are the caller's (`renderAction`: checkout S6, plan
 * change S5), so this list stays the same for every flow.
 */

type Schemas = components["schemas"];
type Plan = Schemas["Plan"];
type Subscription = Schemas["Subscription"];

export type RenderPlanAction = (plan: Plan, action: PlanAction) => ReactNode;

const UNAVAILABLE_TEXT: Readonly<Record<Extract<PlanAction, { kind: "unavailable" }>["reason"], string | null>> = {
  past_due: "Недоступно до оплаты",
  internal: null,
};

function awaitingText(plan: Plan, pendingPlanId: string | null, plans: readonly Plan[]): string {
  if (pendingPlanId === plan.id) return "Оплата этого тарифа не завершена";
  const pendingName = pendingPlanId === null ? null : planNameById(plans, pendingPlanId);
  return pendingName === null ? "Недоступно, пока не завершена оплата" : `Недоступно, пока не завершена оплата тарифа «${pendingName}»`;
}

/** One note over the list instead of a «Цена уточняется» line in every card; a plan with a price shows it in its card. */
export const PRICES_PENDING_TEXT = "Цены тарифов уточняются.";
export const SOME_PRICES_PENDING_TEXT = "Для тарифов без указанной цены цена уточняется.";

export function pricesNoteOf(plans: readonly Plan[]): string | null {
  const withoutPrice = plans.filter((plan) => !plan.price).length;
  if (withoutPrice === 0) return null;
  return withoutPrice === plans.length ? PRICES_PENDING_TEXT : SOME_PRICES_PENDING_TEXT;
}

const periodEndOf = (subscription: Subscription, fallback: string): string =>
  subscription.current_period_end ? utcDate(subscription.current_period_end) : fallback;

/** When the scheduled downgrade starts, as the subscription view writes it; «следующего окна квоты» without it. */
const DEFAULT_SCHEDULED_FROM = "начала следующего окна квоты";

function statusOf(action: PlanAction, subscription: Subscription, plan: Plan, plans: readonly Plan[], scheduledFrom: string): string | null {
  switch (action.kind) {
    case "current": return "Текущий тариф";
    case "resume": return `Текущий тариф, доступ до ${periodEndOf(subscription, "конца периода")}`;
    case "keep": return `Текущий тариф до ${scheduledFrom}`;
    case "scheduled": return `С ${scheduledFrom}`;
    case "unavailable": return UNAVAILABLE_TEXT[action.reason];
    case "awaitingPayment": return awaitingText(plan, action.pendingPlanId, plans);
    case "checkout": case "pendingOther": case "change": return null;
  }
}

function PlanCard({ plan, plans, action, subscription, scheduledFrom, renderAction }: {
  readonly plan: Plan; readonly plans: readonly Plan[]; readonly action: PlanAction; readonly subscription: Subscription; readonly scheduledFrom: string; readonly renderAction: RenderPlanAction | undefined;
}) {
  const titleId = useId();
  const status = statusOf(action, subscription, plan, plans, scheduledFrom);
  return <li className="report-panel flex flex-col gap-3" aria-labelledby={titleId}>
    <h3 id={titleId} className="text-base font-semibold">{planDisplayName(plan)}</h3>
    <dl className="flex flex-col gap-1 text-sm">
      <div className="flex flex-wrap justify-between gap-x-2"><dt className="text-text-secondary">Включено в месяц</dt><dd className="tabular-nums">{formatCount(plan.included_events)}</dd></div>
      <div className="flex flex-wrap justify-between gap-x-2"><dt className="text-text-secondary">Остановка приёма ({stopPercentOf(plan.stop_point_events, plan.included_events)} %)</dt><dd className="tabular-nums">{formatCount(plan.stop_point_events)}</dd></div>
      <div className="flex flex-wrap justify-between gap-x-2"><dt className="text-text-secondary">Staging</dt><dd className="tabular-nums">{formatCount(plan.staging_limit_events)}</dd></div>
      {plan.price ? <div className="flex flex-wrap justify-between gap-x-2"><dt className="text-text-secondary">Цена</dt><dd className="tabular-nums">{`${formatMoney(plan.price)} в месяц`}</dd></div> : null}
    </dl>
    {status === null ? null : <p className="text-sm font-semibold">{status}</p>}
    {renderAction?.(plan, action)}
  </li>;
}

export function PlanCatalog({ subscription, hasLiveCheckout = false, scheduledFrom = DEFAULT_SCHEDULED_FROM, renderAction }: {
  readonly subscription: Subscription;
  readonly hasLiveCheckout?: boolean;
  /** When a scheduled downgrade starts: the next quota window (QA 4-05 M3), written by the subscription view. */
  readonly scheduledFrom?: string;
  readonly renderAction?: RenderPlanAction | undefined;
}) {
  const titleId = useId();
  const query = usePlans();
  return <section aria-labelledby={titleId} className="flex flex-col gap-3">
    <h2 id={titleId} className="text-lg font-semibold">Тарифы</h2>
    <DataBlock query={query} loading={{ kind: "portfolio", label: "Загрузка тарифов" }} isEmpty={(list) => purchasablePlans(list.items).length === 0}
      empty={<p className="text-sm text-text-secondary">Тарифов для оформления сейчас нет.</p>}
      render={(list) => <>
        {pricesNoteOf(purchasablePlans(list.items)) === null ? null : <p className="text-sm text-text-secondary">{pricesNoteOf(purchasablePlans(list.items))}</p>}
        <ul className="grid gap-4 md:grid-cols-2">{purchasablePlans(list.items).map((plan) => (
          <PlanCard key={plan.id} plan={plan} plans={list.items} action={planActionOf(subscription, plan, { plans: list.items, hasLiveCheckout })} subscription={subscription} scheduledFrom={scheduledFrom} renderAction={renderAction} />
        ))}</ul>
      </>} />
  </section>;
}
