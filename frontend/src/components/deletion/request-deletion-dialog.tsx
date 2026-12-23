"use client";

import { useState } from "react";

import { DELETION_WARNING } from "@/components/management/organization-queries";
import { ActionFeedback, destructiveButtonClass, Dialog, Field, secondaryButtonClass } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { utcDate } from "@/lib/billing/billing-format";
import { useSubscription } from "@/lib/billing/billing-queries";
import { refreshAfterDeletionChange, requestDeletion, requestOperation, type DeletionTarget } from "@/lib/deletion/deletion-target";
import { useServices } from "@/lib/services";

/**
 * The confirmation of a deletion request (4-05 S7): the text of lifecycle.md
 * word for word, and for an organization's owner what happens to the
 * subscription and its next charge (lifecycle.md «Учёт и оплата»). The
 * request asks for the password on 403 `reauth_required` and repeats itself;
 * 429 `deletion_rate_limited` waits out `Retry-After` (`useAction`).
 */

const CONFIRM_LABEL: Readonly<Record<DeletionTarget["type"], string>> = {
  organization: "Подтвердить удаление организации",
  project: "Подтвердить удаление проекта",
};

function NextChargeText({ organizationId }: { readonly organizationId: string }) {
  const { isOwner, query } = useSubscription(organizationId);
  const subscription = query.data;
  if (isOwner !== true || subscription === undefined) return null;
  if (subscription.next_payment_at === null || subscription.next_payment_at === undefined || subscription.cancel_at_period_end) return null;
  return <p>Подписка не продлится: следующего списания {utcDate(subscription.next_payment_at)} не будет.</p>;
}

/** lifecycle.md «Тексты для пользователя» (dialog text) and ADR-0007 (exports): a file already downloaded cannot be recalled. */
const EXPORTS_NOTE = "Ранее скачанные экспорты отозвать нельзя.";

const SUMMARY: Readonly<Record<DeletionTarget["type"], readonly string[]>> = {
  organization: [
    "Организация и все её проекты станут недоступны сразу.",
    "7 дней удаление можно отменить. Затем данные удаляются из рабочих систем в течение 48 часов, из резервных копий — не позже чем через 35 дней.",
    "Подписка не продлится, а когда пройдут 7 дней, она будет отменена сразу.",
    EXPORTS_NOTE,
  ],
  project: [
    "Проект и его данные станут недоступны сразу.",
    "7 дней удаление можно отменить. Затем данные удаляются из рабочих систем в течение 48 часов, из резервных копий — не позже чем через 35 дней.",
    EXPORTS_NOTE,
  ],
};

/** Names compare as typed, apart from the spaces around them and the Unicode form of the letters. */
const normalizedName = (value: string): string => value.trim().normalize("NFC");

export function RequestDeletionDialog({ target, title, onClose, onRequested, confirmName }: {
  readonly target: DeletionTarget;
  readonly title: string;
  readonly onClose: () => void;
  /** After the request is accepted, before the dialog closes. */
  readonly onRequested?: () => Promise<void>;
  /** When set, the person types this name before the delete button works (a guard of the screen only; the server's rules are unchanged). */
  readonly confirmName?: string;
}) {
  const { api, queryClient } = useServices();
  const action = useAction();
  const [typedName, setTypedName] = useState("");
  const isNameRequired = confirmName !== undefined;
  const isNameTyped = !isNameRequired || normalizedName(typedName) === normalizedName(confirmName);
  const confirm = () => void action.run(async () => {
    await requestDeletion(api, target);
    await refreshAfterDeletionChange(queryClient, target);
    await onRequested?.();
    onClose();
  });
  return <Dialog title={title} onClose={onClose}>
    <div className="flex flex-col gap-4 text-sm">
      <ul className="list-disc space-y-1 pl-5">{SUMMARY[target.type].map((line) => <li key={line}>{line}</li>)}</ul>
      {target.type === "organization" ? <NextChargeText organizationId={target.organizationId} /> : null}
      <details className="rounded-control border border-border px-3 py-2">
        <summary className="min-h-11 cursor-pointer py-2 font-semibold">Подробнее: сроки, копии и экспорты</summary>
        <div className="flex flex-col gap-3 pb-2">
          <p>{DELETION_WARNING}</p>
          {target.type === "organization" ? <p>После отмены удаления возобновится только подписка, которую отменило удаление.</p> : null}
        </div>
      </details>
      {isNameRequired ? <Field label={<>Чтобы подтвердить, введите название организации: «<strong>{confirmName}</strong>»</>} name="confirm-name" autoComplete="off" spellCheck={false} value={typedName} onChange={(event) => setTypedName(event.target.value)} /> : null}
      <ActionFeedback action={action} operation={requestOperation(target)} />
      <div className="flex flex-wrap gap-3">
        <button type="button" className={secondaryButtonClass} data-autofocus onClick={onClose}>Отмена</button>
        <button type="button" className={destructiveButtonClass} disabled={!isNameTyped || action.pending || action.remaining > 0} onClick={confirm}>{CONFIRM_LABEL[target.type]}</button>
      </div>
    </div>
  </Dialog>;
}
