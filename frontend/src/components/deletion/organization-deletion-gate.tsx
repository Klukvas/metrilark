"use client";

import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, type ReactNode } from "react";

import { organizationSettingsHref } from "@/components/deletion/deletion-banner";
import { LoadingBlock } from "@/components/states";
import {
  canCancelOrganizationDeletion,
  isOrganizationDataClosed,
  isOrganizationWaitingForDeletion,
  ORGANIZATION_DATA_CLOSED_TEXT,
  ORGANIZATION_DATA_GONE_TEXT,
  ORGANIZATION_DATA_WAITS_TEXT,
  ORGANIZATION_WAITS_FOR_DELETION_TEXT,
  organizationCancelHintText,
} from "@/lib/deletion/deletion-cancel-rule";
import { ApiError } from "@/lib/api/errors";
import { useSession } from "@/lib/queries";
import { queryKeys } from "@/lib/query/keys";
import { useNow } from "@/lib/time/use-now";

/**
 * The frame of every organization page that reads the organization's data.
 * The API answers 409 `organization_deleting` to all of those reads in every
 * `deleting.*` state, so while the organization is being deleted the page asks
 * for nothing and says one calm thing instead of an error; the shell's banner
 * above it carries the rest. The state comes from the session, the banner's
 * own source, not from the failed requests. An unknown state is not «data
 * gone»: the page is rendered as usual.
 * - cancel closed (fenced, purging, verifying, past `purge_after`): the data is going for good;
 * - scheduled and cancellable: unavailable until the deletion is cancelled, with the
 *   cancel's deadline and, for the owner only, the link to where the cancel is.
 */

const linkClass = "self-start underline underline-offset-4";

export interface OrganizationDeletionGateProps {
  readonly organizationId: string;
  /** The page's heading, kept while its content is replaced by the state line. */
  readonly title: string;
  readonly loadingLabel: string;
  /** Whose data the page shows: «Проекты и отчёты …» for the projects page, «Данные организации …» for the others. */
  readonly subject?: "projects" | "data";
  /** Small line over the heading, if the page has one. */
  readonly eyebrow?: string;
  /**
   * What the page shows in place of its content while the organization is in
   * deletion, instead of the state line (the settings page keeps its deletion panel).
   */
  readonly whenDeleting?: ReactNode;
  readonly children: ReactNode;
}

function StateFrame({ title, eyebrow, children }: { readonly title: string; readonly eyebrow: string | undefined; readonly children: ReactNode }) {
  const titleId = useId();
  return (
    <section aria-labelledby={titleId} className="flex min-w-0 flex-col gap-5">
      <div>
        {eyebrow === undefined ? null : <p className="mb-1 text-xs text-text-secondary">{eyebrow}</p>}
        <h1 id={titleId} className="text-2xl font-semibold">
          {title}
        </h1>
      </div>
      <div role="status" className="report-panel flex flex-col gap-2 text-sm">
        {children}
      </div>
    </section>
  );
}

/**
 * A session that still says «active» while the API answers 409
 * `organization_deleting` is stale: read it again, so the gate takes over
 * instead of the page keeping a retryable error.
 */
function useRefreshSessionOnDeleting(): void {
  const queryClient = useQueryClient();
  useEffect(
    () =>
      queryClient.getQueryCache().subscribe((event) => {
        if (event.type !== "updated" || event.action.type !== "error") return;
        const error: unknown = event.action.error;
        if (!(error instanceof ApiError) || error.code !== "organization_deleting") return;
        if (queryClient.isFetching({ queryKey: queryKeys.session() }) > 0) return;
        void queryClient.invalidateQueries({ queryKey: queryKeys.session() });
      }),
    [queryClient],
  );
}

export function OrganizationDeletionGate({ organizationId, title, loadingLabel, subject = "data", eyebrow, whenDeleting, children }: OrganizationDeletionGateProps) {
  useRefreshSessionOnDeleting();
  const now = useNow();
  const session = useSession();
  const organization = session.data?.organizations.find((item) => item.id === organizationId);
  // The state is known before anything is asked: no request to a closed organization, no flash of errors.
  if (session.isPending) return <LoadingBlock label={loadingLabel} />;
  const deletion = organization?.deletion;
  if (deletion === null || deletion === undefined) return <>{children}</>;
  const isClosed = isOrganizationDataClosed(deletion, now);
  const isWaiting = isOrganizationWaitingForDeletion(deletion, now);
  if (!isClosed && !isWaiting) return <>{children}</>;
  if (whenDeleting !== undefined) return <>{whenDeleting}</>;
  if (isClosed) {
    return (
      <StateFrame title={title} eyebrow={eyebrow}>
        <p>{subject === "projects" ? ORGANIZATION_DATA_CLOSED_TEXT : ORGANIZATION_DATA_GONE_TEXT}</p>
      </StateFrame>
    );
  }
  return (
    <StateFrame title={title} eyebrow={eyebrow}>
      <p>
        {subject === "projects" ? ORGANIZATION_WAITS_FOR_DELETION_TEXT : ORGANIZATION_DATA_WAITS_TEXT} {organizationCancelHintText(deletion, organization?.role, now)}
      </p>
      {canCancelOrganizationDeletion(organization?.role) ? (
        <a href={organizationSettingsHref(organizationId)} className={linkClass}>
          Отменить удаление
        </a>
      ) : null}
    </StateFrame>
  );
}
