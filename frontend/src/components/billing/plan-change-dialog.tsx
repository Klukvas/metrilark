"use client";

import { useState } from "react";

import { ActionFeedback, Dialog, primaryButtonClass, secondaryButtonClass } from "@/components/management/ui";
import { LoadingBlock } from "@/components/states";
import { actionErrorText } from "@/lib/actions/messages";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { changePlan, usePaymentIntents } from "@/lib/billing/billing-actions";
import { usePlanPreview } from "@/lib/billing/billing-queries";
import { usePaymentAction } from "@/lib/billing/use-payment-action";
import { CONFIRM_LABEL, CONSEQUENCE_TEXT, effectiveText, KIND_TITLE, priceText, retentionText } from "@/lib/billing/plan-change-text";
import { queryKeys } from "@/lib/query/keys";
import { useServices } from "@/lib/services";

/**
 * The plan change dialog (4-05 S5): before any change the owner sees its
 * kind, price, when it takes effect, its consequences and the history depth
 * (`previewPlanChange`); the confirmation sends `changePlan`. An upgrade and
 * a cancel may answer 403 `reauth_required`: `useAction` asks for the
 * password and repeats the same request with the same Idempotency-Key. 202
 * is not the change yet — the provider confirms it (D-14).
 */

type Preview = components["schemas"]["PlanChangePreview"];

const isStale = (error: unknown): boolean => error instanceof ApiError && error.code === "invalid_state";

function PreviewFailure({ error, onRetry, isRetrying }: { readonly error: unknown; readonly onRetry: () => void; readonly isRetrying: boolean }) {
  return <div className="flex flex-col gap-2">
    <p role="alert" className="rounded-control border border-danger bg-danger-subtle p-3">{actionErrorText(error, "previewPlanChange")}</p>
    <button type="button" className={secondaryButtonClass} disabled={isRetrying} onClick={onRetry}>{isStale(error) ? "Обновить" : "Повторить"}</button>
  </div>;
}

function PreviewFacts({ preview }: { readonly preview: Preview }) {
  return <>
    <dl className="grid gap-2 sm:grid-cols-2">
      <div><dt className="text-xs text-text-secondary">Изменение</dt><dd>{KIND_TITLE[preview.kind]}</dd></div>
      <div><dt className="text-xs text-text-secondary">Цена</dt><dd className="tabular-nums">{priceText(preview)}</dd></div>
      <div className="sm:col-span-2"><dt className="text-xs text-text-secondary">Когда</dt><dd className="tabular-nums">{effectiveText(preview)}</dd></div>
    </dl>
    {preview.consequences.length === 0 ? null : <ul className="list-disc space-y-1 pl-5">
      {preview.consequences.map((code) => <li key={code}>{CONSEQUENCE_TEXT[code]}</li>)}
    </ul>}
    <p>{retentionText(preview.retention)}</p>
  </>;
}

/** Which change the dialog offers: what a button chose, kept by the screen. */
export interface PlanChangeChoice {
  /** A plan id, `cancel` or `resume`; the current plan with a scheduled downgrade keeps it. */
  readonly planId: string;
  readonly title: string;
  /** The button's own words, when the kind's default does not fit (keeping the current plan is a `resume`). */
  readonly confirmLabel?: string;
}

export interface PlanChangeDialogProps extends PlanChangeChoice {
  readonly organizationId: string;
  readonly onClose: () => void;
}

export function PlanChangeDialog({ organizationId, planId, title, confirmLabel, onClose }: PlanChangeDialogProps) {
  const services = useServices();
  const preview = usePlanPreview(organizationId, planId);
  const intents = usePaymentIntents();
  const action = usePaymentAction();
  const [isAccepted, setAccepted] = useState(false);
  const refresh = () => {
    void services.queryClient.invalidateQueries({ queryKey: queryKeys.subscription(organizationId) });
    void preview.refetch();
  };
  const confirm = () => void action.run(async () => {
    await changePlan(services, intents, organizationId, planId);
    await services.queryClient.invalidateQueries({ queryKey: queryKeys.subscription(organizationId) });
    setAccepted(true);
  });
  const data = preview.data;
  return <Dialog title={title} onClose={onClose}>
    <div className="flex flex-col gap-4 text-sm">
      {isAccepted ? <>
        <p role="status">Ждём подтверждения провайдера: изменение вступит в силу после него.</p>
        <button type="button" className={secondaryButtonClass} onClick={onClose}>Закрыть</button>
      </> : <>
        {preview.isError ? <PreviewFailure error={preview.error} onRetry={refresh} isRetrying={preview.isFetching} /> : null}
        {data === undefined && !preview.isError ? <LoadingBlock label="Загрузка условий" /> : null}
        {data === undefined ? null : <PreviewFacts preview={data} />}
        <ActionFeedback action={action} operation="changePlan" />
        {isStale(action.error) ? <button type="button" className={secondaryButtonClass} onClick={refresh}>Обновить</button> : null}
        {data === undefined ? null : <button type="button" className={primaryButtonClass} disabled={action.pending || action.remaining > 0} onClick={confirm}>
          {confirmLabel ?? CONFIRM_LABEL[data.kind]}
        </button>}
      </>}
    </div>
  </Dialog>;
}
