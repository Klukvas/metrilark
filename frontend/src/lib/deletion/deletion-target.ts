import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import type { ActionOperation } from "@/lib/actions/messages";
import { queryKeys } from "@/lib/query/keys";
import type { AppServices } from "@/lib/services";

/**
 * The deletion of an organization or a project (lifecycle.md; ADR-0007): one
 * set of requests and rules for both, so the settings screens, the project
 * list and the lifecycle gate show the same thing.
 */

type Schemas = components["schemas"];
type Deletion = Schemas["Deletion"];
type Role = Schemas["Role"];
type Api = AppServices["api"];

export type DeletionTarget =
  | { readonly type: "organization"; readonly organizationId: string }
  | { readonly type: "project"; readonly organizationId: string; readonly projectId: string };

export const deletionQueryKey = (target: DeletionTarget) => target.type === "organization"
  ? queryKeys.organizationDeletion(target.organizationId)
  : queryKeys.projectDeletion(target.organizationId, target.projectId);

/** lifecycle.md, roles: an organization is deleted and restored by its owner, a project by an owner or admin. */
export const canChangeDeletion = (target: DeletionTarget, role: Role | null): boolean =>
  role === "owner" || (target.type === "project" && role === "admin");

export const REQUIRED_ROLE_TEXT: Readonly<Record<DeletionTarget["type"], string>> = {
  organization: "Отменить удаление может владелец организации.",
  project: "Отменить удаление может владелец или администратор организации.",
};

export const requestOperation = (target: DeletionTarget): ActionOperation =>
  target.type === "organization" ? "requestOrganizationDeletion" : "requestProjectDeletion";
export const cancelOperation = (target: DeletionTarget): ActionOperation =>
  target.type === "organization" ? "cancelOrganizationDeletion" : "cancelProjectDeletion";

/** Cancellable only in `deleting.scheduled`, before the fence and before `purge_after` (ADR-0007). */
export function isCancellable(deletion: Deletion, now: number): boolean {
  return deletion.state === "deleting.scheduled" && !deletion.fenced_at && now < Date.parse(deletion.purge_after);
}

/** The automatic deletion of an unpaid organization: cancelling it is «Сохранить данные» (ADR-0004 п. 2а). */
export const isAutomatic = (deletion: Deletion): boolean => deletion.requested_by.kind === "system";

export async function readDeletion(api: Api, target: DeletionTarget, signal: AbortSignal): Promise<Deletion> {
  if (target.type === "organization") {
    return unwrap(await api.GET("/v1/orgs/{org_id}/deletion", { params: { path: { org_id: target.organizationId } }, signal }));
  }
  return unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/deletion", { params: { path: { org_id: target.organizationId, project_id: target.projectId } }, signal }));
}

export async function requestDeletion(api: Api, target: DeletionTarget): Promise<Deletion> {
  if (target.type === "organization") {
    return unwrap(await api.POST("/v1/orgs/{org_id}/deletion", { params: { path: { org_id: target.organizationId } } }));
  }
  return unwrap(await api.POST("/v1/orgs/{org_id}/projects/{project_id}/deletion", { params: { path: { org_id: target.organizationId, project_id: target.projectId } } }));
}

export async function cancelDeletion(api: Api, target: DeletionTarget): Promise<Deletion> {
  if (target.type === "organization") {
    return unwrap(await api.DELETE("/v1/orgs/{org_id}/deletion", { params: { path: { org_id: target.organizationId } } }));
  }
  return unwrap(await api.DELETE("/v1/orgs/{org_id}/projects/{project_id}/deletion", { params: { path: { org_id: target.organizationId, project_id: target.projectId } } }));
}

/** After a request or a cancel: the session, the lists and the entity's lifecycle state are read again. */
export async function refreshAfterDeletionChange(queryClient: AppServices["queryClient"], target: DeletionTarget): Promise<void> {
  await Promise.all([
    queryClient.invalidateQueries({ queryKey: queryKeys.session() }),
    queryClient.invalidateQueries({ queryKey: ["organizations"] }),
    queryClient.invalidateQueries({ queryKey: queryKeys.projects(target.organizationId) }),
  ]);
}
