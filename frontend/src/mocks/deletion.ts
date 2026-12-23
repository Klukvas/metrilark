import type { components } from "@/lib/api/schema.gen";
import { isCancellable, type DeletionTarget } from "@/lib/deletion/deletion-target";

import { withDataKept } from "./billing";
import { withRoleOverride } from "./roles";
import { cookie, failure, readState, response, writeState, type MockState } from "./state";

/**
 * The deletion routes of the mock build (4-05 S7; lifecycle.md, ADR-0007):
 * a request needs the password (repeats too) and the role — owner for an
 * organization, owner or admin for a project; a repeat in `deleting.*`
 * returns the resource with 200; a cancel works only in `deleting.scheduled`
 * before `purge_after`, and cancelling an automatic deletion is «Сохранить
 * данные». `mlk_deletion_case=<id>[,<id>…]` picks what the real API does
 * rarely:
 * - `cancel-unavailable` — the cancel answers 503 with `Retry-After` and the
 *   deletion is postponed by 72 h with `cancel_pending_at`;
 * - `rate-limited` — a new project deletion answers 429 `deletion_rate_limited`;
 * - `system` — a new organization deletion is the automatic one (`requested_by: system`);
 * - `fenced` / `verifying` — the deletion is read past the fence: no cancel,
 *   with `live_purge_deadline`, and for `verifying` with `backups_expire_by`.
 * The clock is `Date.now()`, which Playwright's clock controls.
 */

type Schemas = components["schemas"];
type Deletion = Schemas["Deletion"];

export const DELETION_CASE_COOKIE = "mlk_deletion_case";

const HOUR_MS = 3_600_000;
const DAY_MS = 24 * HOUR_MS;
const CANCEL_WINDOW_MS = 7 * DAY_MS;
const CANCEL_POSTPONE_MS = 72 * HOUR_MS;
const LIVE_PURGE_MS = 48 * HOUR_MS;
const BACKUP_EXPIRY_MS = 35 * DAY_MS;
const CANCEL_RETRY_AFTER_S = 30;
const RATE_LIMIT_RETRY_AFTER_S = 3600;

const iso = (ms: number): string => new Date(ms).toISOString();
const isChosen = (id: string): boolean => decodeURIComponent(cookie(DELETION_CASE_COOKIE) ?? "").split(",").includes(id);
const targetIdOf = (target: DeletionTarget): string => (target.type === "organization" ? target.organizationId : target.projectId);

/** The resource as read: past the fence when a case says so. */
function shown(resource: Deletion): Deletion {
  if (!isChosen("fenced") && !isChosen("verifying")) return resource;
  const fencedAt = Date.parse(resource.requested_at) + CANCEL_WINDOW_MS;
  const livePurgeDeadline = fencedAt + LIVE_PURGE_MS;
  return isChosen("verifying")
    ? { ...resource, state: "deleting.verifying", fenced_at: iso(fencedAt), live_purge_deadline: iso(livePurgeDeadline), backups_expire_by: iso(livePurgeDeadline + BACKUP_EXPIRY_MS) }
    : { ...resource, state: "deleting.fenced", fenced_at: iso(fencedAt), live_purge_deadline: iso(livePurgeDeadline) };
}

function summaryOf(resource: Deletion | null): Schemas["DeletionSummary"] | null {
  if (resource === null) return null;
  return { state: resource.state, requested_at: resource.requested_at, purge_after: resource.purge_after, cancel_pending_at: resource.cancel_pending_at ?? null };
}

/** The entity's `lifecycle_state` and `deletion` follow its deletion resource, in every list that carries them. */
function withDeletion(state: MockState, target: DeletionTarget, resource: Deletion | null): MockState {
  const id = targetIdOf(target);
  const deletions = resource === null
    ? Object.fromEntries(Object.entries(state.deletions).filter(([key]) => key !== id))
    : { ...state.deletions, [id]: resource };
  const entity = { lifecycle_state: resource?.state ?? "active", deletion: summaryOf(resource) } as const;
  if (target.type === "project") {
    const items = (state.projects[target.organizationId]?.items ?? []).map((item) => (item.id === id ? { ...item, ...entity } : item));
    return { ...state, deletions, projects: { ...state.projects, [target.organizationId]: { items } } };
  }
  return {
    ...state, deletions,
    organizations: state.organizations.map((item) => (item.id === id ? { ...item, ...entity } : item)),
    session: { ...state.session, organizations: state.session.organizations.map((item) => (item.id === id ? { ...item, ...entity } : item)) },
  };
}

function roleRefusal(state: MockState, target: DeletionTarget): Response | null {
  const role = withRoleOverride(state.session.organizations).find((item) => item.id === target.organizationId)?.role;
  if (target.type === "organization") return role === "owner" ? null : failure(403, "insufficient_role", { required_role: "owner" });
  return role === "owner" || role === "admin" ? null : failure(403, "insufficient_role", { required_role: "admin" });
}

function request(state: MockState, target: DeletionTarget, stored: Deletion | undefined): Response {
  if (!state.reauthenticated) return failure(403, "reauth_required");
  if (stored !== undefined) return response(200, shown(stored));
  if (target.type === "project" && isChosen("rate-limited")) {
    return response(429, { code: "deletion_rate_limited", message: "Mock request could not be completed" }, { "Retry-After": String(RATE_LIMIT_RETRY_AFTER_S) });
  }
  const now = Date.now();
  const resource: Deletion = {
    target: { type: target.type, id: targetIdOf(target) }, state: "deleting.scheduled", requested_at: iso(now), purge_after: iso(now + CANCEL_WINDOW_MS),
    requested_by: target.type === "organization" && isChosen("system") ? { kind: "system" } : { kind: "user", user_id: state.session.user.id, name: state.session.user.name ?? null, user_deleted: false },
    cancel_pending_at: null, fenced_at: null, live_purge_deadline: null, completed_at: null, backups_expire_by: null,
  };
  writeState(withDeletion(state, target, resource));
  return response(202, resource);
}

function cancel(state: MockState, target: DeletionTarget, stored: Deletion | undefined): Response {
  if (stored === undefined) return failure(409, "invalid_lifecycle_state");
  const now = Date.now();
  if (!isCancellable(shown(stored), now)) return failure(409, "deletion_not_cancellable");
  if (isChosen("cancel-unavailable")) {
    const purgeAfter = Math.max(Date.parse(stored.purge_after), now + CANCEL_POSTPONE_MS);
    writeState(withDeletion(state, target, { ...stored, cancel_pending_at: iso(now), purge_after: iso(purgeAfter) }));
    return response(503, { code: "temporarily_unavailable", message: "Mock request could not be completed" }, { "Retry-After": String(CANCEL_RETRY_AFTER_S) });
  }
  const cancelled = withDeletion(state, target, null);
  writeState(stored.requested_by.kind === "system" ? withDataKept(cancelled, target.organizationId) : cancelled);
  return response(200, { ...stored, state: "active" } satisfies Deletion);
}

export function handleDeletion(method: string, target: DeletionTarget): Response {
  const state = readState();
  const stored = state.deletions[targetIdOf(target)];
  if (method === "GET") return stored === undefined ? failure(404, "not_found") : response(200, shown(stored));
  const refused = roleRefusal(state, target);
  if (refused !== null) return refused;
  if (method === "POST") return request(state, target, stored);
  if (method === "DELETE") return cancel(state, target, stored);
  return failure(405, "method_not_allowed");
}
