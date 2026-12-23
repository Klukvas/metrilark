"use client";

import { useId, type ReactNode } from "react";

import { DataBlock } from "@/components/reports/data-block";
import { ReportSkeleton } from "@/components/reports/loading";
import type { components } from "@/lib/api/schema.gen";
import { utcDate, utcDateTime } from "@/lib/billing/billing-format";
import { usePlans, useSubscription, useUsage } from "@/lib/billing/billing-queries";
import { canCancelSubscription } from "@/lib/billing/plan-action";
import { planNameById } from "@/lib/billing/plan-name";

import { PaymentDetails } from "./next-payment";
import { PlanCatalog, type RenderPlanAction } from "./plan-catalog";
import { SubscriptionFacts } from "./subscription-facts";

/**
 * The «Подписка» section (4-05 S4; stage-4-screens.md «Подписка»): one view
 * per subscription state and the plan catalog — for an owner only; another
 * role sees «Недостаточно прав» and `getSubscription` is not sent. The
 * actions are the caller's: a button appears only with its handler (plan
 * change and cancel S5, checkout S6, wiring S8), so this view never sends a
 * payment request by itself.
 */

type Subscription = components["schemas"]["Subscription"];

export interface SubscriptionActionSlots {
  /** The live checkout block (S6): the owner came back from it (`?checkout=`). */
  readonly liveCheckout?: ReactNode;
  /**
   * «Продолжить оплату» for `pending` without the return (QA 4-05 M1): the
   * screen cannot tell a live checkout from a payment the provider took, so
   * it offers to continue the payment of that plan.
   */
  readonly renderContinuePayment?: (planId: string) => ReactNode;
  readonly onResume?: () => void;
  readonly onKeepCurrent?: () => void;
  readonly onCancel?: () => void;
  /** An action is in flight: the buttons wait for it. */
  readonly isBusy?: boolean;
  readonly renderPlanAction?: RenderPlanAction;
}

const hasLiveCheckout = (slots: SubscriptionActionSlots): boolean => slots.liveCheckout !== undefined && slots.liveCheckout !== null;

const BUTTON_CLASS = "min-h-11 self-start rounded-control border border-control-border bg-surface px-3";

function PlanName({ planId }: { readonly planId: string | null | undefined }) {
  const plans = usePlans().data?.items;
  if (planId === null || planId === undefined) return <>—</>;
  return <>{planNameById(plans, planId)}</>;
}

function ActionButton({ label, onClick, isBusy }: { readonly label: string; readonly onClick: (() => void) | undefined; readonly isBusy: boolean }) {
  if (onClick === undefined) return null;
  return <button type="button" className={BUTTON_CLASS} disabled={isBusy} onClick={onClick}>{label}</button>;
}

function NoneView({ subscription }: { readonly subscription: Subscription }) {
  if (subscription.trial_available) return <p>Пробный период на 30 дней начнётся с созданием первого проекта. Тариф можно выбрать и сразу.</p>;
  return <>
    <p>{subscription.trial_ends_at ? `Пробный период закончился ${utcDateTime(subscription.trial_ends_at)}.` : "Пробного периода нет."} Приём событий начнётся после оформления подписки.</p>
    {subscription.data_kept_at ? <p>Данные сохранены по вашему запросу {utcDateTime(subscription.data_kept_at)}.</p> : null}
  </>;
}

function PendingView({ subscription, slots }: { readonly subscription: Subscription; readonly slots: SubscriptionActionSlots }) {
  const notFinished = <p>Оплата тарифа «<PlanName planId={subscription.plan_id} />» не завершена.</p>;
  if (hasLiveCheckout(slots)) return <>{notFinished}{slots.liveCheckout}</>;
  const planId = subscription.plan_id;
  return <>
    {notFinished}
    <p className="text-text-secondary">Если вы уже оплатили, тариф начнёт действовать после подтверждения провайдера.</p>
    {planId === null || planId === undefined ? null : slots.renderContinuePayment?.(planId)}
  </>;
}

/**
 * When a scheduled downgrade starts (QA 4-05 M3). `Subscription` has no date
 * for it; the contract fixes it as the start of the next quota window, a
 * calendar month UTC (`previewPlanChange` `effective_at` of a downgrade) —
 * the end of the current window of `getUsage`. Not `current_period_end`: the
 * provider's period need not match the month (gate N-29). Without the usage
 * the window is named instead of a date.
 */
function useScheduledChangeStart(organizationId: string, subscription: Subscription): string | null {
  const isScheduled = subscription.scheduled_plan_id !== null && subscription.scheduled_plan_id !== undefined;
  const window = useUsage(organizationId, { enabled: isScheduled }).data?.window;
  if (!isScheduled) return null;
  return window?.kind === "calendar_month" ? utcDate(window.end) : "начала следующего месяца (UTC)";
}

function ActiveView({ subscription, slots, scheduledFrom }: { readonly subscription: Subscription; readonly slots: SubscriptionActionSlots; readonly scheduledFrom: string | null }) {
  const isBusy = slots.isBusy ?? false;
  const periodEnd = subscription.current_period_end ? utcDate(subscription.current_period_end) : "конца периода";
  return <>
    <p>Тариф «<PlanName planId={subscription.plan_id} />».</p>
    {subscription.cancel_at_period_end ? <>
      <p>Подписка отменена. Доступ до {periodEnd}.</p>
      <ActionButton label="Возобновить" onClick={slots.onResume} isBusy={isBusy} />
    </> : null}
    {subscription.scheduled_plan_id ? <>
      <p>С {scheduledFrom} — тариф «<PlanName planId={subscription.scheduled_plan_id} />».</p>
      <ActionButton label="Оставить текущий тариф" onClick={slots.onKeepCurrent} isBusy={isBusy} />
    </> : null}
    <PaymentDetails subscription={subscription} />
  </>;
}

function PastDueView({ subscription }: { readonly subscription: Subscription }) {
  return <>
    <p>Тариф «<PlanName planId={subscription.plan_id} />».</p>
    <p role="status" className="rounded-control border border-warning bg-warning-subtle px-3 py-2">
      Обновить способ оплаты в кабинете пока нельзя{subscription.ingest_stops_at ? `. Если оплата не поступит до ${utcDateTime(subscription.ingest_stops_at)}, приём событий остановится` : ""}. Сменить тариф сейчас нельзя, отменить подписку — можно.
    </p>
  </>;
}

function CanceledView({ subscription }: { readonly subscription: Subscription }) {
  return <>
    <p>{subscription.canceled_at ? `Подписка на тариф закончилась ${utcDateTime(subscription.canceled_at)}.` : "Подписка закончилась."} Чтобы снова принимать события, выберите тариф.</p>
    {subscription.retention_reduces_at ? <p>С {utcDateTime(subscription.retention_reduces_at)} сроки хранения истории станут как у пробного периода.</p> : null}
  </>;
}

function StateDetails({ subscription, slots, scheduledFrom }: { readonly subscription: Subscription; readonly slots: SubscriptionActionSlots; readonly scheduledFrom: string | null }) {
  switch (subscription.state) {
    case "none": return <NoneView subscription={subscription} />;
    case "trialing": return <p>Пробный период до {subscription.trial_ends_at ? utcDateTime(subscription.trial_ends_at) : "конца срока"}. Чтобы приём событий не остановился, выберите тариф.</p>;
    case "pending": return <PendingView subscription={subscription} slots={slots} />;
    case "active": return <ActiveView subscription={subscription} slots={slots} scheduledFrom={scheduledFrom} />;
    case "past_due": return <PastDueView subscription={subscription} />;
    case "canceled": return <CanceledView subscription={subscription} />;
    case "internal": return <p>Служебная организация оператора: оплата не нужна, тариф не меняется.</p>;
  }
}

function SubscriptionDetails({ organizationId, subscription, slots }: { readonly organizationId: string; readonly subscription: Subscription; readonly slots: SubscriptionActionSlots }) {
  const scheduledFrom = useScheduledChangeStart(organizationId, subscription);
  return <div className="flex flex-col gap-6">
    <div className="flex flex-col gap-3 text-sm">
      <SubscriptionFacts facts={subscription} />
      <StateDetails subscription={subscription} slots={slots} scheduledFrom={scheduledFrom} />
      {canCancelSubscription(subscription) ? <ActionButton label="Отменить подписку" onClick={slots.onCancel} isBusy={slots.isBusy ?? false} /> : null}
    </div>
    {subscription.state === "internal" ? null : <PlanCatalog subscription={subscription} hasLiveCheckout={hasLiveCheckout(slots)} renderAction={slots.renderPlanAction} {...(scheduledFrom === null ? {} : { scheduledFrom })} />}
  </div>;
}

function OwnerOnly() {
  return <div className="flex flex-col gap-2 rounded-card border border-border bg-surface-raised p-4 text-sm">
    <p role="status" className="font-semibold">Недостаточно прав</p>
    <p>Подпиской управляет владелец организации.</p>
  </div>;
}

export function SubscriptionView({ organizationId, ...slots }: { readonly organizationId: string } & SubscriptionActionSlots) {
  const titleId = useId();
  const { isOwner, query } = useSubscription(organizationId);
  return <section className="report-panel flex flex-col gap-3" aria-labelledby={titleId}>
    <h2 id={titleId} className="report-heading">Подписка</h2>
    {isOwner === null ? <ReportSkeleton kind="diagnostics" label="Загрузка подписки" /> : null}
    {isOwner === false ? <OwnerOnly /> : null}
    {isOwner === true ? <DataBlock query={query} loading={{ kind: "diagnostics", label: "Загрузка подписки" }} isEmpty={() => false}
      render={(subscription) => <SubscriptionDetails organizationId={organizationId} subscription={subscription} slots={slots} />} /> : null}
  </section>;
}
