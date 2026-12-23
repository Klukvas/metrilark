"use client";

import { DataText } from "@/components/data/data-text";
import { panelClass, QueryState } from "@/components/management/ui";
import { actorLabel } from "@/lib/audit/actor-label";
import type { ProjectRef } from "@/lib/query/keys";
import { usePropertyDeletion, type PropertyDeletion } from "@/lib/settings/property-registry";
import { DELETION_STATE_LABELS, registryDateTime, type PropertyDeletionState } from "@/lib/settings/property-texts";

/**
 * Where a key deletion is (4-13 S4). The id lives in `?deletion=<id>` (R7),
 * so the status survives a reload; the operation is polled every 10 s until
 * `completed`. Deadlines come from the operation itself: removal from the
 * analytical store by `live_purge_deadline`, backups gone by
 * `backups_expire_by` once it is known.
 */

const STAGES: readonly PropertyDeletionState[] = ["hidden", "purging", "verifying", "completed"];

function Stages({ state }: { readonly state: PropertyDeletionState }) {
  const current = STAGES.indexOf(state);
  return <ol className="flex flex-col gap-1">{STAGES.map((stage, index) => <li key={stage} aria-current={index === current ? "step" : undefined}
    className={index === current ? "font-semibold" : index < current ? "text-text-primary" : "text-text-secondary"}>
    {index < current || state === "completed" ? "✓ " : null}{DELETION_STATE_LABELS[stage]}
  </li>)}</ol>;
}

function Facts({ deletion }: { readonly deletion: PropertyDeletion }) {
  const actor = actorLabel(deletion.requested_by);
  return <dl className="grid gap-x-4 gap-y-1 text-sm sm:grid-cols-[auto_1fr]">
    <dt className="text-text-secondary">Ключи</dt><dd>{deletion.keys.map((key, index) => <span key={key}>{index > 0 ? ", " : null}<DataText value={key} /></span>)}</dd>
    <dt className="text-text-secondary">Запросил</dt><dd>{deletion.requested_by.kind === "user" && deletion.requested_by.user_deleted !== true ? <DataText value={actor} /> : actor}, {registryDateTime(deletion.requested_at)}</dd>
    {deletion.state !== "completed" && deletion.live_purge_deadline !== undefined ? <><dt className="text-text-secondary">Удаление из хранилища</dt><dd>не позже {registryDateTime(deletion.live_purge_deadline)}</dd></> : null}
    {deletion.completed_at ? <><dt className="text-text-secondary">Удалено из рабочих хранилищ</dt><dd>{registryDateTime(deletion.completed_at)}</dd></> : null}
    {deletion.backups_expire_by ? <><dt className="text-text-secondary">Резервные копии истекут</dt><dd>не позже {registryDateTime(deletion.backups_expire_by)}</dd></> : null}
  </dl>;
}

/** An unknown or foreign operation id is a missing deletion, not a missing project. */
const DELETION_NOT_FOUND_TEXT = "Операция удаления не найдена.";

export function PropertyDeletionStatus({ project, deletionId }: { readonly project: ProjectRef; readonly deletionId: string }) {
  const query = usePropertyDeletion(project, deletionId);
  return <section aria-labelledby="property-deletion-title" className={panelClass}>
    <h2 id="property-deletion-title" className="text-lg font-semibold">Удаление данных ключей</h2>
    <QueryState query={query} notFoundText={DELETION_NOT_FOUND_TEXT}>
      {query.data === undefined ? null : <>
        <Stages state={query.data.state} />
        <Facts deletion={query.data} />
      </>}
    </QueryState>
  </section>;
}
