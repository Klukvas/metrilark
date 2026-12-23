import type { components } from "@/lib/api/schema.gen";
import { z } from "@/lib/validation";

import { allErrorCases } from "../../fixtures/dto/errors";
import { propertyKeyRegistry } from "../../fixtures/dto/property-keys";
import { answerOf, chosenErrorOf } from "./error-cases";
import { schemaFailure } from "./field-errors";
import { resolveProject, type MockProjectRoute } from "./project-route";
import { withRoleOverride } from "./roles";
import { chosenServiceCase } from "./service-cases";
import { settingsAnswer, settingsOf } from "./settings";
import { failure, mockId, response, writeState, type MockPropertyDeletion, type MockState } from "./state";

/**
 * Property key moderation and deletion of the mock build (4-13 S2):
 * - `approve` and `deny` change the key's status in the registry and the
 *   project's moderation lists, without a password; a `deleted` key is 409;
 * - `requestPropertyDeletion` asks for the password (403 `reauth_required`
 *   until `/auth/reauth`), marks the keys `deleted` at once and allows 10
 *   operations a day per project (429 `deletion_rate_limited`);
 * - `getPropertyDeletion` moves `hidden → purging → verifying → completed`,
 *   one stage per poll.
 * Both need owner or admin, as the API's `x-required-role: admin`.
 */

type Schemas = components["schemas"];
type PropertyKeyList = Schemas["PropertyKeyList"];
type KeyStatus = Schemas["PropertyKeyInfo"]["status"];

const DELETION_LIMIT = 10;
const HOUR_MS = 3_600_000;
const DAY_MS = 24 * HOUR_MS;
const LIVE_PURGE_MS = 48 * HOUR_MS;
/** Backups live 35 days after the data leaves the live stores; the mock rounds up to a day more. */
const BACKUPS_MS = 36 * DAY_MS;
const STAGES: readonly MockPropertyDeletion["state"][] = ["hidden", "purging", "verifying", "completed"];

const KEY_ROUTE = /^\/v1\/orgs\/[^/]+\/projects\/[^/]+\/properties\/([^/]+)\/(approve|deny)$/;
const DELETION_ROUTE = /^\/v1\/orgs\/[^/]+\/projects\/[^/]+\/property-deletions(?:\/([^/]+))?$/;
const DELETION_REQUEST = z.object({ keys: z.array(z.string().regex(/^[a-z][a-z0-9_]{0,63}$/)).min(1).max(20) }).strict();

const iso = (time: number) => new Date(time).toISOString();
const errorAnswer = (id: string): Response => {
  const found = allErrorCases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`The error fixture ${id} is missing`);
  return answerOf(found);
};
const publicDeletion = (deletion: MockPropertyDeletion): Schemas["PropertyDeletion"] => ({
  id: deletion.id, project_id: deletion.project_id, keys: deletion.keys, state: deletion.state, requested_at: deletion.requested_at,
  requested_by: deletion.requested_by, completed_at: deletion.completed_at ?? null, backups_expire_by: deletion.backups_expire_by ?? null,
  ...(deletion.live_purge_deadline === undefined ? {} : { live_purge_deadline: deletion.live_purge_deadline }),
});

/** The registry with the statuses approve, deny and deletion gave its keys. */
export function withKeyStatuses(registry: PropertyKeyList, state: MockState, projectId: string): PropertyKeyList {
  const statuses = state.propertyStatuses[projectId];
  if (statuses === undefined) return registry;
  return { ...registry, items: registry.items.map((item) => ({ ...item, status: statuses[item.key] ?? item.status })) };
}

function roleRefusal({ state, organizationId }: MockProjectRoute): Response | null {
  const role = withRoleOverride(state.session.organizations).find((item) => item.id === organizationId)?.role;
  return role === "owner" || role === "admin" ? null : failure(403, "insufficient_role", { required_role: "admin" });
}

function withStatuses(state: MockState, projectId: string, keys: readonly string[], status: KeyStatus): MockState {
  const changed = Object.fromEntries(keys.map((key) => [key, status]));
  return { ...state, propertyStatuses: { ...state.propertyStatuses, [projectId]: { ...state.propertyStatuses[projectId], ...changed } } };
}

const without = (items: readonly string[], key: string) => items.filter((item) => item !== key);
const including = (items: readonly string[], key: string) => (items.includes(key) ? [...items] : [...items, key]);

function moderate(route: MockProjectRoute, key: string, action: "approve" | "deny"): Response {
  const status = withKeyStatuses(propertyKeyRegistry, route.state, route.project.id).items.find((item) => item.key === key)?.status;
  if (status === undefined) return failure(404, "not_found");
  if (status === "deleted") return failure(409, "invalid_state");
  const settings = settingsOf(route);
  const lists = action === "approve"
    ? { property_denylist: without(settings.property_denylist, key), property_allowlist: settings.property_policy === "allowlist" ? including(settings.property_allowlist, key) : [...settings.property_allowlist] }
    : { property_denylist: including(settings.property_denylist, key), property_allowlist: without(settings.property_allowlist, key) };
  const updated: Schemas["ProjectSettings"] = {
    ...settings, ...lists, config_version: settings.config_version + 1, updated_at: iso(Date.now()),
    updated_by: { kind: "user", user_id: route.state.session.user.id, user_deleted: false },
  };
  const state = withStatuses(route.state, route.project.id, [key], action === "approve" ? "allowed" : "denied");
  writeState({ ...state, settings: { ...state.settings, [route.project.id]: updated } });
  return settingsAnswer(200, updated);
}

function requestDeletion(route: MockProjectRoute, body: unknown): Response {
  const { state, project } = route;
  if (!state.reauthenticated) return errorAnswer("err-property-deletion-reauth");
  const parsed = DELETION_REQUEST.safeParse(body);
  if (!parsed.success) return schemaFailure(parsed.error);
  const deletions = state.propertyDeletions[project.id] ?? [];
  const now = Date.now();
  if (deletions.filter((item) => now - Date.parse(item.requested_at) < DAY_MS).length >= DELETION_LIMIT) return errorAnswer("err-property-deletion-rate-limited");
  const sequence = state.sequence + 1;
  const { user } = state.session;
  const deletion: MockPropertyDeletion = {
    id: mockId("pdl", sequence), project_id: project.id, keys: [...new Set(parsed.data.keys)], state: "hidden", requested_at: iso(now),
    requested_by: { kind: "user", user_id: user.id, name: user.name ?? null, user_deleted: false },
    live_purge_deadline: iso(now + LIVE_PURGE_MS), completed_at: null, backups_expire_by: null, polls: 0,
  };
  const next = withStatuses(state, project.id, deletion.keys, "deleted");
  writeState({ ...next, sequence, propertyDeletions: { ...next.propertyDeletions, [project.id]: [deletion, ...deletions] } });
  return response(202, publicDeletion(deletion));
}

/** One stage per poll; the backups' deadline is known from `verifying` on. */
function advanced(deletion: MockPropertyDeletion): MockPropertyDeletion {
  if (deletion.state === "completed") return deletion;
  const stage = STAGES[STAGES.indexOf(deletion.state) + 1] ?? "completed";
  const requestedAt = Date.parse(deletion.requested_at);
  return {
    ...deletion, state: stage, polls: deletion.polls + 1,
    backups_expire_by: stage === "verifying" || stage === "completed" ? iso(requestedAt + BACKUPS_MS) : null,
    completed_at: stage === "completed" ? iso(Date.now()) : null,
  };
}

function readDeletion(route: MockProjectRoute, deletionId: string): Response {
  const deletions = route.state.propertyDeletions[route.project.id] ?? [];
  const found = deletions.find((item) => item.id === deletionId);
  if (found === undefined) return failure(404, "not_found");
  const next = advanced(found);
  if (next !== found) {
    writeState({ ...route.state, propertyDeletions: { ...route.state.propertyDeletions, [route.project.id]: deletions.map((item) => (item.id === deletionId ? next : item)) } });
  }
  return response(200, publicDeletion(next));
}

function operationOf(method: string, path: string): { readonly operation: string; readonly subject: string } | null {
  const key = KEY_ROUTE.exec(path);
  if (key !== null) return method === "POST" ? { operation: key[2] === "approve" ? "approvePropertyKey" : "denyPropertyKey", subject: decodeURIComponent(key[1] ?? "") } : null;
  const deletion = DELETION_ROUTE.exec(path);
  if (deletion === null) return null;
  const deletionId = deletion[1];
  if (deletionId === undefined) return method === "POST" ? { operation: "requestPropertyDeletion", subject: "" } : null;
  return method === "GET" ? { operation: "getPropertyDeletion", subject: deletionId } : null;
}

export function handlePropertyRegistry(request: Request, path: string, body: unknown): Response | null {
  if (!KEY_ROUTE.test(path) && !DELETION_ROUTE.test(path)) return null;
  const match = operationOf(request.method, path);
  if (match === null) return failure(405, "method_not_allowed");
  const route = resolveProject(path);
  if (route === null) return null;
  if (route instanceof Response) return route;
  const fixed = chosenErrorOf(match.operation) ?? chosenServiceCase(match.operation);
  if (fixed !== null) return fixed;
  const refused = roleRefusal(route);
  if (refused !== null) return refused;
  switch (match.operation) {
    case "approvePropertyKey": return moderate(route, match.subject, "approve");
    case "denyPropertyKey": return moderate(route, match.subject, "deny");
    case "requestPropertyDeletion": return requestDeletion(route, body);
    default: return readDeletion(route, match.subject);
  }
}
