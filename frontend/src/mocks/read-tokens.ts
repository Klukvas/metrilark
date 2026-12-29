import type { components } from "@/lib/api/schema.gen";
import { z } from "@/lib/validation";
import { fieldFailure } from "./field-errors";
import { failure, mockId, readState, response, writeState } from "./state";

type Schemas = components["schemas"];

const DAY_MS = 86_400_000;
const NAME_MAX = 60;
const ACTIVE_LIMIT = 5;
const ENDED_SHOWN_DAYS = 30;
/** As the handler: unknown fields, wrong types and an unreadable date are refused. */
const tokenInput = z.strictObject({ name: z.string(), expires_at: z.iso.datetime({ offset: true }).nullish() });
const ROUTE = /^\/v1\/orgs\/([^/]+)\/read-tokens(?:\/([^/]+))?$/;

const isActive = (token: Schemas["ReadToken"]): boolean => token.revoked_at === null && Date.parse(token.expires_at) > Date.now();

/** Active first, then those that ended within 30 days, newest first (`listReadTokens`). */
function listed(tokens: readonly Schemas["ReadToken"][]): Schemas["ReadToken"][] {
  const horizon = Date.now() - ENDED_SHOWN_DAYS * DAY_MS;
  return tokens.filter((token) => Date.parse(token.revoked_at ?? token.expires_at) >= horizon)
    .sort((left, right) => Number(isActive(right)) - Number(isActive(left)) || right.created_at.localeCompare(left.created_at));
}

function nameCode(name: string): string | null {
  const length = [...name].length;
  if (length === 0) return "required";
  if (length > NAME_MAX) return "too_long";
  return /\p{Cc}/u.test(name) ? "invalid_format" : null;
}

/** The order of the server: body, fields, step-up, limit. */
function create(organizationId: string, body: unknown): Response {
  const parsed = tokenInput.safeParse(body);
  if (!parsed.success) return fieldFailure([{ path: "/", code: "invalid" }]);
  // The real clock, not `MOCK_NOW`: the screen judges «expired» by the browser's time.
  const now = Date.now();
  const expires = parsed.data.expires_at ? Date.parse(parsed.data.expires_at) : now + 90 * DAY_MS;
  const badName = nameCode(parsed.data.name);
  if (badName !== null) return fieldFailure([{ path: "/name", code: badName }]);
  if (expires <= now) return fieldFailure([{ path: "/expires_at", code: "not_in_future" }]);
  if (expires > now + 365 * DAY_MS) return fieldFailure([{ path: "/expires_at", code: "too_far" }]);
  const state = readState();
  if (!state.reauthenticated) return failure(403, "reauth_required");
  const tokens = state.readTokens[organizationId] ?? [];
  if (tokens.filter(isActive).length >= ACTIVE_LIMIT) return failure(409, "limit_exceeded");
  const sequence = state.sequence + 1;
  const suffix = String(sequence).padStart(4, "0").slice(-4);
  const token: Schemas["ReadToken"] = {
    id: mockId("rtk", sequence), name: parsed.data.name, display_prefix: `mlk_rt_${suffix}`,
    created_at: new Date(now).toISOString(), expires_at: new Date(expires).toISOString(), last_used_at: null, revoked_at: null,
  };
  writeState({ ...state, sequence, readTokens: { ...state.readTokens, [organizationId]: [...tokens, token] } });
  return response(201, { token, secret: `mlk_rt_${suffix}${"0".repeat(41)}MOCK` } satisfies Schemas["ReadTokenCreated"]);
}

function revoke(organizationId: string, tokenId: string): Response {
  const state = readState();
  const tokens = state.readTokens[organizationId] ?? [];
  if (!tokens.some((token) => token.id === tokenId)) return failure(404, "not_found");
  const revokedAt = new Date().toISOString();
  const updated = tokens.map((token) => token.id === tokenId ? { ...token, revoked_at: token.revoked_at ?? revokedAt } : token);
  writeState({ ...state, readTokens: { ...state.readTokens, [organizationId]: updated } });
  return response(204);
}

export function handleReadTokens(method: string, path: string, body: unknown): Response | undefined {
  const match = ROUTE.exec(path);
  if (match === null) return undefined;
  const organizationId = match[1] ?? "";
  const tokenId = match[2];
  if (!readState().session.organizations.some((organization) => organization.id === organizationId)) return failure(403, "not_member");
  if (tokenId !== undefined) return method === "DELETE" ? revoke(organizationId, tokenId) : undefined;
  if (method === "GET") return response(200, { items: listed(readState().readTokens[organizationId] ?? []) } satisfies Schemas["ReadTokenList"]);
  return method === "POST" ? create(organizationId, body) : undefined;
}
