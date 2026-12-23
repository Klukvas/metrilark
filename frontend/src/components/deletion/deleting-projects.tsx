"use client";

import { DataText } from "@/components/data/data-text";
import { linkButtonClass } from "@/components/controls";
import { ErrorBlock, isNoAccessError } from "@/components/states";
import type { components } from "@/lib/api/schema.gen";
import { CANCEL_UNFINISHED_TEXT, cancelUntilText, isSummaryCancellable } from "@/lib/deletion/deletion-cancel-rule";
import { useProjects } from "@/lib/queries";
import { useNow } from "@/lib/time/use-now";

/**
 * Projects whose deletion is under way, under the portfolio. The portfolio
 * report counts active projects only (`getPortfolioReport`), so without this
 * list a project in its 7-day cancel window would vanish from the page and
 * its cancel button could only be found by knowing the URL. `listProjects`
 * returns such projects with `lifecycle_state` and a short `deletion`.
 * A deletion that can still be cancelled (the banner's rule) links to the
 * project's settings, where the cancel lives for the roles that may cancel;
 * past the cancel window or the fence the project is only «удаляется», with
 * no action. While the list loads, or if it failed but an earlier answer is
 * cached, the portfolio above stands on its own; a failure with nothing to
 * show says so.
 */

type Project = components["schemas"]["Project"];

const SECTION_TITLE = "Проекты в удалении";
const DELETING_TEXT = "Удаляется. Отменить удаление уже нельзя.";
const WRAP_LONG_NAMES = "max-w-full min-w-0 [overflow-wrap:anywhere]";

const isDeleting = (project: Project): boolean => project.lifecycle_state !== "active" && project.registry_hold === null;

function DeletingProject({ organizationId, project }: { readonly organizationId: string; readonly project: Project }) {
  const now = useNow();
  const deletion = project.deletion;
  const canCancel = deletion !== null && project.lifecycle_state === "deleting.scheduled" && isSummaryCancellable(deletion, now);
  return <li className="report-panel flex min-w-0 flex-col gap-1 text-sm">
    <span className="font-semibold [overflow-wrap:anywhere]"><DataText value={project.name} /></span>
    {canCancel
      ? <span>Удаление запланировано. {cancelUntilText(deletion.purge_after)}{deletion.cancel_pending_at ? ` ${CANCEL_UNFINISHED_TEXT}` : ""}</span>
      : <span>{DELETING_TEXT}</span>}
    {canCancel
      ? <a className={`${linkButtonClass} ${WRAP_LONG_NAMES} self-start`} href={`/o/${organizationId}/p/${project.id}/settings`}>Настройки проекта: <DataText value={project.name} /></a>
      : null}
  </li>;
}

export function DeletingProjects({ organizationId }: { readonly organizationId: string }) {
  const query = useProjects(organizationId);
  // The portfolio above already says there is no access: not twice.
  if (query.isError && isNoAccessError(query.error)) return null;
  if (query.isError && query.data === undefined) return <ErrorBlock context="general" error={query.error} onRetry={() => { void query.refetch(); }} />;
  const projects = query.data?.items.filter(isDeleting) ?? [];
  if (projects.length === 0) return null;
  return <section aria-labelledby="deleting-projects-title" className="flex min-w-0 flex-col gap-3">
    <h2 id="deleting-projects-title" className="text-lg font-semibold">{SECTION_TITLE}</h2>
    <ul className="flex flex-col gap-3">{projects.map((project) => <DeletingProject key={project.id} organizationId={organizationId} project={project} />)}</ul>
  </section>;
}
