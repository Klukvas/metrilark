"use client";

import { useEffect } from "react";

import { primaryButtonClass, secondaryButtonClass } from "@/components/management/ui";
import { LoadingBlock } from "@/components/states";
import { actionErrorText } from "@/lib/actions/messages";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { useCheckoutStatus } from "@/lib/billing/billing-queries";
import { queryKeys } from "@/lib/query/keys";
import { useServices } from "@/lib/services";

import { CheckoutFeedback, type CheckoutProps } from "./checkout-start";
import { useCheckoutLeave } from "./use-checkout-leave";

/**
 * The checkout the owner came back from (`?checkout=<id>`; 4-05 S6). The
 * return activates nothing: until the backend settles the checkout the
 * screen says it waits (`role="status"`) and polls; after 10 minutes it says
 * the polling stopped until «Проверить статус» (QA 4-05 m7). A failed payment is shown
 * as a failure by its `error_code`, never as a generic error or a success.
 */

type Checkout = components["schemas"]["Checkout"];

const FAILURE_TEXT: Readonly<Record<NonNullable<Checkout["error_code"]>, string>> = {
  payment_failed: "Оплата отклонена. Проверьте способ оплаты и попробуйте снова.",
  provider_error: "Ошибка провайдера оплаты. Повторите позже.",
};

function failureText(checkout: Checkout): string {
  return checkout.error_code ? FAILURE_TEXT[checkout.error_code] : "Оплата не прошла. Попробуйте снова.";
}

/**
 * A settled checkout changes what the subscription shows: completed starts
 * the plan, failed or expired brings the former state back (`createCheckout`:
 * the derived `pending` ends with the checkout; QA 4-05 M2). Either way the
 * subscription and the quota are read again once.
 */
function useRefreshOnSettled(organizationId: string, checkout: Checkout | undefined): void {
  const { queryClient } = useServices();
  const settledState = checkout === undefined || checkout.state === "pending" ? null : checkout.state;
  useEffect(() => {
    if (settledState === null) return;
    void queryClient.invalidateQueries({ queryKey: queryKeys.subscription(organizationId) });
    void queryClient.invalidateQueries({ queryKey: queryKeys.usage(organizationId) });
  }, [queryClient, organizationId, settledState]);
}

export function CheckoutStatus({ organizationId, origins, navigation, checkoutId }: CheckoutProps & { readonly checkoutId: string }) {
  const { query, restart, stopped } = useCheckoutStatus(organizationId, checkoutId);
  const leave = useCheckoutLeave(organizationId, origins, navigation);
  const checkout = query.data;
  useRefreshOnSettled(organizationId, checkout);
  const check = <button type="button" className={secondaryButtonClass} disabled={query.isFetching} onClick={restart}>Проверить статус</button>;
  if (checkout === undefined) {
    if (!query.isError) return <LoadingBlock label="Проверяем оплату" />;
    const isMissing = query.error instanceof ApiError && query.error.status === 404;
    return <div className="flex flex-col gap-2 text-sm">
      <p role="alert">{isMissing ? "Оплата не найдена." : actionErrorText(query.error, "getCheckout")}</p>
      {isMissing ? null : check}
    </div>;
  }
  const payAgain = <button type="button" className={primaryButtonClass} disabled={!leave.isAvailable || leave.action.pending || leave.action.remaining > 0} onClick={() => leave.pay(checkout.plan_id)}>Оплатить снова</button>;
  return <div className="flex flex-col gap-2 text-sm">
    {checkout.state === "pending" ? <>
      <p role="status">Ждём подтверждения оплаты.</p>
      {stopped ? <p className="text-text-secondary">Автоматическая проверка остановлена: прошло 10 минут. Нажмите «Проверить статус».</p> : null}
      <div className="flex flex-wrap gap-2">
        <button type="button" className={primaryButtonClass} disabled={!leave.isAvailable} onClick={() => leave.reopen(checkout)}>Открыть страницу оплаты</button>
        {check}
      </div>
    </> : null}
    {checkout.state === "completed" ? <p role="status">Оплата подтверждена.</p> : null}
    {checkout.state === "failed" ? <><p role="alert">{failureText(checkout)}</p>{payAgain}</> : null}
    {checkout.state === "expired" ? <><p role="alert">Сессия оплаты истекла.</p>{payAgain}</> : null}
    <CheckoutFeedback leave={leave} />
  </div>;
}
