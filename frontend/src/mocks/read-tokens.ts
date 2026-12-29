import type { components } from "@/lib/api/schema.gen";
import { z } from "@/lib/validation";
import { fieldFailure } from "./field-errors";
import { failure, mockId, readState, response, writeState } from "./state";

type Schemas = components["schemas"];

const DAY_MS = 86_400_000;
const tokenInput = z.object({ name: z.string().min(1).max(60), expires_at: z.string().nullable().optional() });
const ROUTE = /^\/v1\/orgs\/([^/]+)\/read-tokens(?:\/([^/]+))?$/;

const isActive = (token: Schemas["ReadToken"]): boolean => token.revoked_at === null && Date.parse(token.expires_at) > Date.now();

/** Active first, then revoked and expired, newest first (`listReadTokens`). */
function listed(tokens: readonly Schemas["ReadToken"][]): Schemas["ReadToken"][] {
  return [...tokens].sort((left, right) => Number(isActive(right)) - Number(isActive(left)) || right.created_at.localeCompare(left.created_at));
}

function create(organizationId: string, body: unknown): Response {
  const state = readState();
  if (!state.reauthenticated) return failure(403, "reauth_required");
  const parsed = tokenInput.safeParse(body);
  if (!parsed.success) return failure(422, "validation_failed");
  // The real clock, not `MOCK_NOW`: the screen judges «expired» by the browser's time.
  const now = Date.now();
  const expires = parsed.data.expires_at ? Date.parse(parsed.data.expires_at) : now + 90 * DAY_MS;
  if (expires <= now) return fieldFailure([{ path: "/expires_at", code: "not_in_future" }]);
  if (expires > now + 365 * DAY_MS) return fieldFailure([{ path: "/expires_at", code: "too_far" }]);
  const tokens = state.readTokens[organizationId] ?? [];
  if (tokens.filter(isActive).length >= 5) return failure(409, "limit_exceeded");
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
