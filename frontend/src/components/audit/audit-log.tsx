"use client";

import type { InfiniteData } from "@tanstack/react-query";

import { ActorName, TargetLabel } from "@/components/audit/actor-label";
import { AuditDetailsList } from "@/components/audit/audit-details";
import { panelClass } from "@/components/management/ui";
import { DataBlock } from "@/components/reports/data-block";
import { MorePagesButton } from "@/components/reports/more-pages-button";
import { FailureView } from "@/components/reports/failure-view";
import { ReportSkeleton } from "@/components/reports/loading";
import { ErrorBlock } from "@/components/states";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { useAuditEvents, type AuditEventPage } from "@/lib/audit/audit-queries";
import { auditActionLabel, auditDateTime } from "@/lib/audit/audit-texts";
import { firstPagesQuery } from "@/lib/reports/first-pages-query";
import type { ReportFailure } from "@/lib/reports/report-failure";

/**
 * The organization's audit journal (4-13 S5): newest first, «Показать ещё»
 * by `next_cursor`. Only the owner reads it; an admin or a viewer sees
 * «Недостаточно прав» and `listAuditEvents` is never sent, and nothing is
 * shown while the role is unknown. Entries carry no IP or User-Agent — the
 * contract has none — and no raw ids (R8).
 */

type AuditEvent = components["schemas"]["AuditEvent"];

const AUDIT_LOG_TITLE = "Журнал аудита";
const OWNER_ONLY: ReportFailure = { kind: "forbidden", requiredRole: "owner" };
const LOADING = { kind: "diagnostics", label: "Загрузка журнала аудита" } as const;
const EMPTY_TEXT = "Журнал пуст: в организации ещё ничего не происходило.";
const noRetry = (): void => undefined;
/** What every screen says to a foreign and to a missing organization alike: the answer never reveals which. */
const NO_ACCESS = new ApiError(403, "not_member", "Not a member of this organization");

const eventsOf = (data: InfiniteData<AuditEventPage>): readonly AuditEvent[] => data.pages.flatMap((page) => page.items);

function AuditEntry({ organizationId, event }: { readonly organizationId: string; readonly event: AuditEvent }) {
  return <li className="grid gap-2 border-b border-border py-4 last:border-b-0 md:grid-cols-[minmax(0,1fr)_minmax(0,3fr)]">
    <time dateTime={event.at} className="text-sm tabular-nums text-text-secondary">{auditDateTime(event.at)}</time>
    <div className="flex min-w-0 flex-col gap-1 text-sm [overflow-wrap:anywhere]">
      <p className="font-semibold">{auditActionLabel(event.action)}</p>
      <p><span className="text-text-secondary">Кто: </span><ActorName actor={event.actor} /></p>
      <p><span className="text-text-secondary">Объект: </span><TargetLabel organizationId={organizationId} target={event.target} /></p>
      {event.details === undefined ? null : <AuditDetailsList details={event.details} />}
    </div>
  </li>;
}

function OwnerJournal({ organizationId, query }: { readonly organizationId: string; readonly query: ReturnType<typeof useAuditEvents>["query"] }) {
  return <DataBlock query={firstPagesQuery(query)} loading={LOADING} failureTitle="Журнал аудита не загрузился"
    isEmpty={(data) => eventsOf(data).length === 0} empty={<p className="text-sm text-text-secondary">{EMPTY_TEXT}</p>}
    render={(data) => <>
      <ul className="flex flex-col">{eventsOf(data).map((event) => <AuditEntry key={event.id} organizationId={organizationId} event={event} />)}</ul>
      {query.hasNextPage ? <MorePagesButton isFetching={query.isFetchingNextPage} hasFailed={query.isFetchNextPageError} onFetch={() => { void query.fetchNextPage(); }} /> : null}
    </>} />;
}

/**
 * `hasHeading={false}` on a page whose h1 already says «Журнал аудита»: a
 * second heading with the same words is noise for a screen reader, so the
 * section keeps only its name.
 */
export function AuditLog({ organizationId, hasHeading = true }: { readonly organizationId: string; readonly hasHeading?: boolean }) {
  const { isOwner, isOrganizationUnavailable, organizations, query } = useAuditEvents(organizationId);
  const retryOrganizations = () => { void organizations.refetch(); };
  return <section aria-label={AUDIT_LOG_TITLE} className={panelClass}>
    {hasHeading ? <h2 className="text-lg font-semibold">{AUDIT_LOG_TITLE}</h2> : null}
    <p className="text-sm text-text-secondary">Действия в организации, новые сверху. Время указано в UTC.</p>
    {isOwner === null && organizations.isError ? <ErrorBlock context="general" error={organizations.error} onRetry={retryOrganizations} /> : null}
    {isOrganizationUnavailable ? <ErrorBlock context="general" error={NO_ACCESS} onRetry={retryOrganizations} /> : null}
    {isOwner === null && !organizations.isError && !isOrganizationUnavailable ? <ReportSkeleton {...LOADING} /> : null}
    {isOwner === false ? <FailureView failure={OWNER_ONLY} onRetry={noRetry} isRetrying={false} forbiddenText="Журнал видит только владелец организации." /> : null}
    {isOwner === true ? <OwnerJournal organizationId={organizationId} query={query} /> : null}
  </section>;
}
