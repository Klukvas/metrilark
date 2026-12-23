"use client";

import { AuditLog } from "@/components/audit/audit-log";
import { HoldNotice, LifecycleGate } from "@/components/reports/lifecycle-gate";
import { LoadingBlock } from "@/components/states";
import { useSession } from "@/lib/queries";
import { AUDIT_TITLE } from "@/lib/settings/settings-routes";

/**
 * «Журнал аудита» (4-13 S7), under the organization's settings. The journal
 * itself says «Недостаточно прав» to anyone but the owner; an organization on
 * registry hold shows the hold screen instead of the journal.
 */
export function AuditScreen({ organizationId }: { readonly organizationId: string }) {
  const session = useSession();
  const isHeld = Boolean(session.data?.organizations.find((item) => item.id === organizationId)?.registry_hold);
  return <div className="flex min-w-0 flex-col gap-5">
    <h1 className="text-2xl font-semibold">{AUDIT_TITLE}</h1>
    <AuditBody organizationId={organizationId} isPending={session.isPending} isHeld={isHeld} />
  </div>;
}

/** Nothing is read before the session says whether the organization is on hold. */
function AuditBody({ organizationId, isPending, isHeld }: { readonly organizationId: string; readonly isPending: boolean; readonly isHeld: boolean }) {
  if (isPending) return <LoadingBlock label="Загрузка журнала аудита" />;
  if (isHeld) return <HoldNotice entity="organization" />;
  return <LifecycleGate organizationId={organizationId} projectId={null}><AuditLog organizationId={organizationId} hasHeading={false} /></LifecycleGate>;
}
