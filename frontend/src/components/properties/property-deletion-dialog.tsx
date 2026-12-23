"use client";

import { DataText } from "@/components/data/data-text";
import { ActionFeedback, destructiveButtonClass, Dialog, secondaryButtonClass } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import type { ProjectRef } from "@/lib/query/keys";
import { useServices } from "@/lib/services";
import { requestPropertyDeletion, type PropertyDeletion } from "@/lib/settings/property-registry";
import { KEY_BLOCK_TEXT, KEY_DELETION_TEXT } from "@/lib/settings/property-texts";

/**
 * Deletion of 1–20 keys' data after the fact (4-13 S4) — a reaction to a
 * personal data leak, with no way back. The dialog says what happens in
 * lifecycle.md's words. The API asks for a fresh password: `useAction` opens
 * the step-up prompt on 403 `reauth_required` and the user repeats the
 * deletion from there; 429 `deletion_rate_limited` locks the button.
 */

interface PropertyDeletionDialogProps {
  readonly project: ProjectRef;
  readonly keys: readonly string[];
  readonly onClose: () => void;
  readonly onRequested: (deletion: PropertyDeletion) => void;
}

export function PropertyDeletionDialog({ project, keys, onClose, onRequested }: PropertyDeletionDialogProps) {
  const services = useServices();
  const action = useAction();
  const isBusy = action.pending || action.remaining > 0;
  const remove = () => { if (!isBusy) void action.run(async () => { onRequested(await requestPropertyDeletion(services, project, keys)); }); };
  return <Dialog title="Удалить данные ключей?" onClose={onClose}>
    <div className="flex flex-col gap-4 text-sm">
      <div className="flex flex-col gap-1">
        <p className="font-semibold">Ключи ({keys.length}):</p>
        <ul className="flex flex-wrap gap-2">{keys.map((key) => <li key={key} className="rounded-control border border-control-border px-2 py-1"><DataText value={key} /></li>)}</ul>
      </div>
      <p>{KEY_BLOCK_TEXT}.</p>
      <p>{KEY_DELETION_TEXT}.</p>
      <p className="font-semibold">Отменить удаление нельзя. Чтобы только остановить приём значений, запретите ключ — это обратимо.</p>
      <ActionFeedback action={action} operation="requestPropertyDeletion" />
      <div className="flex flex-wrap gap-3">
        <button type="button" className={destructiveButtonClass} aria-disabled={isBusy || undefined} onClick={remove}>{action.pending ? "Удаляем…" : "Удалить данные навсегда"}</button>
        <button type="button" className={secondaryButtonClass} onClick={onClose}>Отмена</button>
      </div>
    </div>
  </Dialog>;
}
