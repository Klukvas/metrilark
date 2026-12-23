import { z } from "@/lib/validation";
import type { components } from "@/lib/api/schema.gen";
import { MOCK_NOW, mockEnvironments } from "../../fixtures/dto/auth-management";
import { chosenErrorOf } from "./error-cases";
import { handleDeletion } from "./deletion";
import { fieldFailure } from "./field-errors";
import { primaryGoalRefusal } from "./goals";
import { withRegistryHold } from "./reports";
import { withRoleOverride } from "./roles";
import { createdSettings, domainsRefusal } from "./settings";
import { readState, writeState, response, failure, mockId } from "./state";
import { nextLocalMidnight } from "./timezone";

export { ROLE_COOKIE, withRoleOverride } from "./roles";

type Schemas = components["schemas"];
const organizationInput = z.object({ name: z.string().min(1) });
const projectInput = organizationInput.extend({ timezone: z.string().default("Etc/UTC"), domains: z.array(z.string().min(1).max(253)).max(20).optional() });
// No default here: a field the patch leaves out stays as it is (a rename kept resetting the timezone).
const projectPatch = organizationInput.extend({ timezone: z.string() }).partial().extend({ primary_goal_id: z.string().nullable().optional() });
/**
 * A zone this runtime knows; the API's allow-list (`TimezoneName`) is narrower,
 * but a name that is no zone at all is refused by both.
 */
function isKnownTimezone(timezone: string): boolean {
  try {
    new Intl.DateTimeFormat("en-US", { timeZone: timezone });
    return true;
  } catch (error) {
    if (error instanceof RangeError) return false;
    throw error;
  }
}

const timezoneRefusal = (timezone: string | undefined): Response | null =>
  timezone === undefined || isKnownTimezone(timezone) ? null : fieldFailure([{ path: "/timezone", code: "timezone_unsupported" }]);

/** The current timezone stays until midnight; asking for it again cancels a waiting change. */
function timezoneChangeOf(project: Schemas["Project"], timezone: string | undefined): Pick<Schemas["Project"], "timezone_change"> | Record<string, never> {
  if (timezone === undefined) return {};
  if (timezone === project.timezone) return { timezone_change: null };
  return { timezone_change: { timezone, effective_at: nextLocalMidnight(project.timezone, new Date(MOCK_NOW)) } };
}

const roleInput = z.object({ role: z.enum(["owner", "admin", "viewer"]) });
const invitationInput = roleInput.extend({ email: z.email() });
const keyInput = z.object({ name: z.string().min(1), environment: z.enum(["production", "staging"]), expires_at: z.string().nullable().optional() });

function organizationRoute(method: string, org: Schemas["Organization"], rest: string, body: unknown): Response | undefined {
  const state = readState();
  if (rest === "" && method === "GET") return response(200, org);
  if (rest === "" && method === "PATCH") {
    const parsed = organizationInput.safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    const updated = { ...org, name: parsed.data.name };
    writeState({ ...state, organizations: state.organizations.map((item) => item.id === org.id ? updated : item), session: { ...state.session, organizations: state.session.organizations.map((item) => item.id === org.id ? { ...item, name: updated.name } : item) } });
    return response(200, updated);
  }
  if (rest === "/members" && method === "GET") return response(200, state.members[org.id] ?? { items: [] });
  if (rest.startsWith("/members/") && ["PATCH", "DELETE"].includes(method)) {
    const id = rest.split("/")[2];
    const parsed = roleInput.safeParse(body);
    if (method === "PATCH" && !parsed.success) return failure(422, "validation_failed");
    const items = (state.members[org.id]?.items ?? []).flatMap((item) => item.user_id !== id ? [item] : method === "DELETE" ? [] : [{ ...item, role: parsed.success ? parsed.data.role : item.role }]);
    writeState({ ...state, members: { ...state.members, [org.id]: { items } } });
    return method === "DELETE" ? response(204) : response(200, items.find((item) => item.user_id === id));
  }
  if (rest === "/invitations" && method === "GET") return response(200, state.invitations[org.id] ?? { items: [] });
  if (rest === "/invitations" && method === "POST") {
    const parsed = invitationInput.safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    const sequence = state.sequence + 1;
    const invitation: Schemas["Invitation"] = { ...parsed.data, email_display: parsed.data.email, id: mockId("inv", sequence), state: "pending", delivery: "queued", created_at: MOCK_NOW, expires_at: "2026-11-21T10:00:00Z" };
    writeState({ ...state, sequence, invitations: { ...state.invitations, [org.id]: { items: [...(state.invitations[org.id]?.items ?? []), invitation] } }, mail: [...state.mail, { recipient: parsed.data.email, path: "/invite", token: `mock_${String(sequence).padStart(38, "0")}`, organizationId: org.id, invitationId: invitation.id }] });
    return response(201, invitation);
  }
  if (rest.startsWith("/invitations/") && ["DELETE", "POST"].includes(method)) {
    const id = rest.split("/")[2];
    const updated = (state.invitations[org.id]?.items ?? []).map((item) => item.id === id ? { ...item, ...(method === "DELETE" ? { state: "revoked" as const } : { delivery: "queued" as const }) } : item);
    writeState({ ...state, invitations: { ...state.invitations, [org.id]: { items: updated } } });
    return method === "DELETE" ? response(204) : response(202);
  }
  if (rest === "/transfer-ownership" && method === "POST") {
    const parsed = z.object({ user_id: z.string(), keep_owner_role: z.boolean() }).safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    const members = state.members[org.id]?.items ?? [];
    const target = members.find((item) => item.user_id === parsed.data.user_id);
    if (!target || target.user_deleted) return failure(404, "not_found");
    const currentRole = parsed.data.keep_owner_role || target.user_id === state.session.user.id ? "owner" : "admin";
    const updated = members.map((item): Schemas["Member"] => item.user_id === target.user_id
      ? { ...item, role: "owner" }
      : item.user_id === state.session.user.id ? { ...item, role: currentRole } : item);
    writeState({ ...state, members: { ...state.members, [org.id]: { items: updated } }, session: {
      ...state.session, organizations: state.session.organizations.map((item) => item.id === org.id ? { ...item, role: currentRole } : item),
    } });
    return response(204);
  }
  return undefined;
}

function projectRoute(method: string, orgId: string, rest: string, body: unknown): Response | undefined {
  const state = readState();
  const list = state.projects[orgId] ?? { items: [] };
  if (rest === "/projects" && method === "GET") return response(200, { items: withRegistryHold(list.items) });
  if (rest === "/projects" && method === "POST") {
    const parsed = projectInput.safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    const { domains, ...input } = parsed.data;
    const refused = timezoneRefusal(input.timezone) ?? (domains === undefined ? null : domainsRefusal(domains));
    if (refused !== null) return refused;
    const sequence = state.sequence + 1;
    const project: Schemas["Project"] = { id: mockId("prj", sequence), organization_id: orgId, ...input, primary_goal_id: null, lifecycle_state: "active", created_at: MOCK_NOW, deletion: null, registry_hold: null };
    const settings = domains === undefined ? state.settings : { ...state.settings, [project.id]: createdSettings(domains) };
    writeState({ ...state, sequence, settings, projects: { ...state.projects, [orgId]: { items: [...list.items, project] } } });
    return response(201, project);
  }
  const match = /^\/projects\/([^/]+)(.*)$/.exec(rest);
  if (!match) return undefined;
  const project = list.items.find((item) => item.id === match[1]);
  if (!project) return failure(404, "not_found");
  const tail = match[2];
  if (tail === "" && method === "GET") return response(200, project);
  if (tail === "" && method === "PATCH") {
    const chosen = chosenErrorOf("updateProject");
    if (chosen !== null) return chosen;
    const parsed = projectPatch.safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    const unsupported = timezoneRefusal(parsed.data.timezone);
    if (unsupported !== null) return unsupported;
    const primaryGoalId = parsed.data.primary_goal_id;
    const refused = primaryGoalId === undefined ? null : primaryGoalRefusal(state, project.id, primaryGoalId);
    if (refused !== null) return refused;
    const updated = {
      ...project, name: parsed.data.name ?? project.name,
      ...timezoneChangeOf(project, parsed.data.timezone),
      ...(primaryGoalId === undefined ? {} : { primary_goal_id: primaryGoalId }),
    };
    writeState({ ...state, projects: { ...state.projects, [orgId]: { items: list.items.map((item) => item.id === project.id ? updated : item) } } });
    return response(200, updated);
  }
  // Listing and rotation are the connection screen's routes (`integration.ts`).
  const environments = state.environments[project.id] ?? mockEnvironments;
  if (tail?.startsWith("/environments/") && method === "PATCH") {
    const environment = environments.items.find((item) => tail.split("/")[2] === item.name);
    if (!environment) return failure(404, "not_found");
    const parsed = z.object({ hostname_filter_enabled: z.boolean() }).safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    const updated: Schemas["Environment"] = { ...environment, hostname_filter_enabled: parsed.data.hostname_filter_enabled };
    writeState({ ...state, environments: { ...state.environments, [project.id]: { items: environments.items.map((item) => item.name === updated.name ? updated : item) } } });
    return response(200, updated);
  }
  if (tail === "/keys" && method === "GET") return response(200, state.keys[project.id] ?? { items: [] });
  if (tail === "/keys" && method === "POST") {
    if (!state.reauthenticated) return failure(403, "reauth_required");
    const parsed = keyInput.safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    const sequence = state.sequence + 1;
    const key: Schemas["BackendKey"] = { name: parsed.data.name, environment: parsed.data.environment, expires_at: parsed.data.expires_at ?? null, id: mockId("key", sequence), prefix: parsed.data.environment === "production" ? "mlk_prod_sk_" : "mlk_stg_sk_", display_suffix: "MOCK", scopes: ["ingest:write"], created_at: MOCK_NOW, unused_90d: false };
    writeState({ ...state, sequence, keys: { ...state.keys, [project.id]: { items: [...(state.keys[project.id]?.items ?? []), key] } } });
    return response(201, { key, secret: `${key.prefix}${"0".repeat(45)}MOCK` } satisfies Schemas["BackendKeyCreated"]);
  }
  if (tail?.startsWith("/keys/") && method === "DELETE") {
    writeState({ ...state, keys: { ...state.keys, [project.id]: { items: (state.keys[project.id]?.items ?? []).map((item) => tail.endsWith(item.id) ? { ...item, revoked_at: MOCK_NOW } : item) } } });
    return response(204);
  }
  if (tail === "/deletion") return handleDeletion(method, { type: "project", organizationId: orgId, projectId: project.id });
  return undefined;
}

export function handleManagement(method: string, path: string, body: unknown): Response | undefined {
  const state = readState();
  if (path === "/v1/orgs" && method === "GET") return response(200, { items: withRoleOverride(state.session.organizations) });
  if (path === "/v1/orgs" && method === "POST") {
    const parsed = organizationInput.safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    const sequence = state.sequence + 1;
    const organization: Schemas["Organization"] = { id: mockId("org", sequence), name: parsed.data.name, lifecycle_state: "active", created_at: MOCK_NOW, deletion: null, registry_hold: null };
    writeState({ ...state, sequence, organizations: [...state.organizations, organization], session: { ...state.session, organizations: [...state.session.organizations, { ...organization, role: "owner" }] }, members: { ...state.members, [organization.id]: { items: [{ user_id: state.session.user.id, email: state.session.user.email, name: state.session.user.name ?? null, user_deleted: false, role: "owner", joined_at: MOCK_NOW }] } } });
    return response(201, organization);
  }
  const match = /^\/v1\/orgs\/([^/]+)(.*)$/.exec(path);
  if (!match) return undefined;
  const organization = state.organizations.find((item) => item.id === match[1]);
  if (!organization || !state.session.organizations.some((item) => item.id === organization.id)) return failure(403, "not_member");
  const rest = match[2] ?? "";
  if (rest === "/deletion") return handleDeletion(method, { type: "organization", organizationId: organization.id });
  return organizationRoute(method, organization, rest, body) ?? projectRoute(method, organization.id, rest, body);
}
