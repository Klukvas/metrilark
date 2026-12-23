"use client";

import { useQuery } from "@tanstack/react-query";

import { ActionFeedback } from "@/components/management/ui";
import { DataBlock } from "@/components/reports/data-block";
import { useAction } from "@/lib/actions/use-action";
import type { components } from "@/lib/api/schema.gen";
import { utcDateTime } from "@/lib/billing/billing-format";
import {
  cancelDeletion, cancelOperation, canChangeDeletion, deletionQueryKey, isAutomatic, isCancellable, readDeletion,
  refreshAfterDeletionChange, REQUIRED_ROLE_TEXT, type DeletionTarget,
} from "@/lib/deletion/deletion-target";
import { guardEpoch } from "@/lib/query/epoch";
import { useServices } from "@/lib/services";
import { useOrganizationRole } from "@/lib/session/project-role";
import { classifyReportFailure } from "@/lib/reports/report-failure";
import { useNow } from "@/lib/time/use-now";

/**
 * The deletion of an organization or a project as lifecycle.md describes it
 * (4-05 S7): until when it can be cancelled, a cancel that did not go
 * through, the deletion past the fence with the date its backups expire, and
 * the automatic deletion of an unpaid organization, whose cancel is
 * «Сохранить данные». Replaces the temporary 4-01 screen.
 */

type Deletion = components["schemas"]["Deletion"];

const BUTTON_CLASS = "min-h-11 self-start rounded-control border border-control-border bg-surface px-3";

function useDeletion(target: DeletionTarget) {
  const { api, epoch } = useServices();
  return useQuery({ queryKey: deletionQueryKey(target), queryFn: guardEpoch(epoch, (signal) => readDeletion(api, target, signal)) });
}

function ProgressText({ deletion }: { readonly deletion: Deletion }) {
  const deadline = deletion.backups_expire_by
    ? `Резервные копии истекут не позже ${utcDateTime(deletion.backups_expire_by)}.`
    : deletion.live_purge_deadline ? `Данные будут удалены из рабочих систем не позже ${utcDateTime(deletion.live_purge_deadline)}.` : null;
  return <p role="status">Удаление идёт, отменить его уже нельзя.{deadline === null ? null : <> {deadline}</>}</p>;
}

function CancelControl({ target, deletion }: { readonly target: DeletionTarget; readonly deletion: Deletion }) {
  const { api, queryClient } = useServices();
  const role = useOrganizationRole(target.organizationId);
  const action = useAction();
  // While the role loads nothing is offered: neither a button nor a refusal that may be wrong.
  if (role === null) return null;
  if (!canChangeDeletion(target, role)) return <p className="text-text-secondary">{REQUIRED_ROLE_TEXT[target.type]}</p>;
  const cancel = () => void action.run(async () => {
    let cancelled: Deletion;
    try {
      cancelled = await cancelDeletion(api, target);
    } catch (error) {
      // A cancel that failed may have postponed the deletion: show its `cancel_pending_at`.
      await queryClient.invalidateQueries({ queryKey: deletionQueryKey(target) });
      throw error;
    }
    // The answer is the resource in `active`; reading it again would be 404.
    queryClient.setQueryData(deletionQueryKey(target), cancelled);
    await refreshAfterDeletionChange(queryClient, target);
  });
  return <>
    <button type="button" className={BUTTON_CLASS} disabled={action.pending || action.remaining > 0} onClick={cancel}>
      {isAutomatic(deletion) ? "Сохранить данные" : "Отменить удаление"}
    </button>
    <ActionFeedback action={action} operation={cancelOperation(target)} />
  </>;
}

function DeletionDetails({ target, deletion }: { readonly target: DeletionTarget; readonly deletion: Deletion }) {
  const cancellable = isCancellable(deletion, useNow());
  if (deletion.state === "active") return <p role="status" className="text-sm">{isAutomatic(deletion) ? "Данные сохранены: удаление отменено, отсчёт автоудаления начат заново." : "Удаление отменено."}</p>;
  return <div className="flex flex-col gap-2 text-sm">
    {isAutomatic(deletion) ? <p className="font-semibold">Автоудаление неоплаченной организации</p> : null}
    {isAutomatic(deletion) ? <p>У организации нет активной подписки 90 дней. «Сохранить данные» отменяет удаление и начинает отсчёт заново; подписку можно оформить после этого.</p> : null}
    {deletion.cancel_pending_at ? <p role="alert">Отмена не завершена ({utcDateTime(deletion.cancel_pending_at)}): удаление отложено. Повторите отмену.</p> : null}
    {cancellable ? <p className="tabular-nums">Отмена доступна до {utcDateTime(deletion.purge_after)}.</p> : <ProgressText deletion={deletion} />}
    {cancellable ? <CancelControl target={target} deletion={deletion} /> : null}
  </div>;
}

/**
 * The entity is deleting (the screen above says so), yet its deletion record is
 * not there to read: «не найден» would contradict the heading, so the panel says
 * only that the dates are not known and offers to read them again.
 */
function DeletionRecordMissing({ onRetry, isRetrying }: { readonly onRetry: () => void; readonly isRetrying: boolean }) {
  return <div className="flex flex-col gap-2 text-sm">
    <p role="status" className="text-text-secondary">Сроки удаления пока недоступны.</p>
    <button type="button" className={BUTTON_CLASS} disabled={isRetrying} onClick={onRetry}>{isRetrying ? "Обновляем…" : "Обновить"}</button>
  </div>;
}

export function DeletionPanel({ target }: { readonly target: DeletionTarget }) {
  const query = useDeletion(target);
  if (query.isError && classifyReportFailure(query.error, { receivedAt: query.errorUpdatedAt, isOnline: true }).kind === "not_found") {
    return <DeletionRecordMissing onRetry={() => void query.refetch()} isRetrying={query.isFetching} />;
  }
  return <DataBlock query={query} loading={{ kind: "diagnostics", label: "Загрузка удаления" }} isEmpty={() => false}
    render={(deletion) => <DeletionDetails target={target} deletion={deletion} />} />;
}
