"use client";

import { DataText } from "@/components/data/data-text";
import type { components } from "@/lib/api/schema.gen";
import { actorLabel } from "@/lib/audit/actor-label";
import { auditTargetLabel } from "@/lib/audit/audit-texts";
import { useProjects } from "@/lib/queries";

/**
 * Who did it and to what, in words (4-13 S5). A user's name is the user's
 * own string and goes through `DataText`; every other actor is a fixed
 * label. A target is its type and, for a project the organization still
 * lists, the project's name — raw ids are never shown (R8).
 */

type AuditEvent = components["schemas"]["AuditEvent"];

/** A name without spaces must wrap on a narrow screen. */
const WRAP_LONG_NAMES = "[overflow-wrap:anywhere]";

export function ActorName({ actor }: { readonly actor: AuditEvent["actor"] }) {
  const label = actorLabel(actor);
  const isUserName = actor.kind === "user" && actor.user_deleted !== true && actor.name !== null && actor.name !== undefined;
  return isUserName ? <DataText value={label} className={WRAP_LONG_NAMES} /> : <>{label}</>;
}

function ProjectTarget({ organizationId, projectId }: { readonly organizationId: string; readonly projectId: string }) {
  const project = useProjects(organizationId).data?.items.find((item) => item.id === projectId);
  if (project === undefined) return <>{auditTargetLabel("project")}</>;
  return <>{auditTargetLabel("project")} «<DataText value={project.name} className={WRAP_LONG_NAMES} />»</>;
}

export function TargetLabel({ organizationId, target }: { readonly organizationId: string; readonly target: AuditEvent["target"] }) {
  if (target.type === "project") return <ProjectTarget organizationId={organizationId} projectId={target.id} />;
  return <>{auditTargetLabel(target.type)}</>;
}
