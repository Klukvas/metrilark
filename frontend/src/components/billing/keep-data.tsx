"use client";

import { useId, useState } from "react";

import { useOrganizations } from "@/components/management/organization-queries";
import { ActionFeedback } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { utcDateTime } from "@/lib/billing/billing-format";
import { keepOrganizationData } from "@/lib/billing/billing-actions";
import { useSubscription } from "@/lib/billing/billing-queries";
import { useServices } from "@/lib/services";

/**
 * «Сохранить данные» of an unpaid organization (ADR-0004 п. 2а; lifecycle.md
 * «Автоудаление»): restarts the 90-day countdown. For an owner, while the
 * subscription carries `auto_deletion_at` and no deletion is scheduled yet —
 * a scheduled one is cancelled in the deletion panel, which is the same
 * «Сохранить данные». The answer replaces the cached subscription.
 */

const BUTTON_CLASS = "min-h-11 self-start rounded-control border border-control-border bg-surface px-3";

export function KeepData({ organizationId }: { readonly organizationId: string }) {
  const titleId = useId();
  const services = useServices();
  const { isOwner, query } = useSubscription(organizationId);
  const organization = useOrganizations().data?.items.find((item) => item.id === organizationId);
  const action = useAction();
  const [keptAt, setKeptAt] = useState<string | null>(null);
  const autoDeletionAt = query.data?.auto_deletion_at;
  if (isOwner !== true || organization?.lifecycle_state !== "active" || !autoDeletionAt) return null;
  const keep = () => void action.run(async () => {
    const subscription = await keepOrganizationData(services, organizationId);
    setKeptAt(subscription.data_kept_at ?? null);
  });
  return <section className="report-panel flex flex-col gap-2 text-sm" aria-labelledby={titleId}>
    <h2 id={titleId} className="report-heading">Сохранить данные</h2>
    <p>Без оплаты организация будет удалена автоматически не раньше {utcDateTime(autoDeletionAt)}.</p>
    <p>«Сохранить данные» начинает отсчёт 90 дней заново. Приём событий и сроки хранения это не меняет.</p>
    {keptAt === null ? null : <p role="status">Данные сохранены {utcDateTime(keptAt)}: отсчёт автоудаления начат заново.</p>}
    <button type="button" className={BUTTON_CLASS} disabled={action.pending || action.remaining > 0} onClick={keep}>Сохранить данные</button>
    <ActionFeedback action={action} operation="keepOrganizationData" />
  </section>;
}
