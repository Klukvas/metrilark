import type { components } from "@/lib/api/schema.gen";

export type ReadToken = components["schemas"]["ReadToken"];

/** createReadToken: more active tokens of one person in one organization are 409 `limit_exceeded`. */
export const ACTIVE_TOKEN_LIMIT = 5;
export const NAME_MAX_LENGTH = 60;

export const LIFETIME_DAYS = [30, 90, 365] as const;
export type LifetimeDays = (typeof LIFETIME_DAYS)[number];
export const DEFAULT_LIFETIME_DAYS: LifetimeDays = 90;

const DAY_MS = 86_400_000;
/** The server refuses more than 365 days from its own clock: stay inside it when the browser clock runs ahead. */
const CLOCK_MARGIN_MS = 3_600_000;
const LONGEST_LIFETIME_DAYS = 365;

export const readTokensKey = (organizationId: string) => ["org", organizationId, "read-tokens"] as const;

export function readLifetime(value: string): LifetimeDays {
  return LIFETIME_DAYS.find((days) => String(days) === value) ?? DEFAULT_LIFETIME_DAYS;
}

export function expiresAt(days: LifetimeDays, now: number): string {
  const margin = days === LONGEST_LIFETIME_DAYS ? CLOCK_MARGIN_MS : 0;
  return new Date(now + days * DAY_MS - margin).toISOString();
}

export type TokenStatus = "active" | "revoked" | "expired";

export function tokenStatus(token: Pick<ReadToken, "expires_at" | "revoked_at">, now: number): TokenStatus {
  if (token.revoked_at !== null) return "revoked";
  return new Date(token.expires_at).getTime() <= now ? "expired" : "active";
}

export function isAtLimit(tokens: readonly ReadToken[], now: number): boolean {
  return tokens.filter((token) => tokenStatus(token, now) === "active").length >= ACTIVE_TOKEN_LIMIT;
}

export function mcpEnvironment(apiOrigin: string, organizationId: string, secret: string): string {
  return [`METRILARK_API_URL=${apiOrigin}`, `METRILARK_ORG=${organizationId}`, `METRILARK_READ_TOKEN=${secret}`].join("\n");
}
