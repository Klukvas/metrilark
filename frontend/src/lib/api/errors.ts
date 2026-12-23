import { parseErrorDetails, parseErrorScope, type ErrorDetails, type ErrorScope } from "@/lib/api/error-details";
import type { components } from "@/lib/api/schema.gen";

export type ErrorCode = components["schemas"]["Error"]["code"];

/** A non-2xx answer of the API with the contract's error code when present. */
export class ApiError extends Error {
  readonly status: number;
  readonly code: ErrorCode | "unknown";
  readonly details: ErrorDetails | undefined;
  /** Which limit answered a 429 (`Error.scope`); the report queue is `organization`. */
  readonly scope: ErrorScope | undefined;
  readonly retryAfterMs: number;
  readonly wasOrganizationMember: boolean | undefined;

  constructor(status: number, code: ErrorCode | "unknown", message: string, options?: { readonly details?: ErrorDetails; readonly scope?: ErrorScope; readonly retryAfterMs?: number; readonly wasOrganizationMember?: boolean }) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
    this.details = options?.details;
    this.scope = options?.scope;
    this.retryAfterMs = options?.retryAfterMs ?? 1_000;
    this.wasOrganizationMember = options?.wasOrganizationMember;
  }
}

function hasCode(body: unknown): body is { code: string; message?: unknown; details?: unknown; scope?: unknown } {
  return typeof body === "object" && body !== null && typeof (body as { code?: unknown }).code === "string";
}

/**
 * Builds an ApiError from a response body. Unknown codes are kept as
 * `unknown`: the contract says a new code is treated as a generic error.
 */
export function toApiError(status: number, body: unknown, knownCodes: ReadonlySet<string>, waitMs = 1_000, wasOrganizationMember?: boolean): ApiError {
  const context = wasOrganizationMember === undefined ? {} : { wasOrganizationMember };
  if (hasCode(body) && knownCodes.has(body.code)) {
    const message = typeof body.message === "string" ? body.message : body.code;
    const details = parseErrorDetails(body.details);
    const scope = parseErrorScope(body.scope);
    return new ApiError(status, body.code as ErrorCode, message, { ...context, ...(details === undefined ? {} : { details }), ...(scope === undefined ? {} : { scope }), retryAfterMs: waitMs });
  }
  return new ApiError(status, "unknown", `HTTP ${status}`, { ...context, retryAfterMs: waitMs });
}

/**
 * What a response means for the client's data (ADR-0003 п. 6, решение 0-14):
 * 401 ends the session. A scoped 403 `not_member` drops the organization only
 * if membership was known in this tab; a foreign link is a local denial.
 */
export type AccessLoss = "session_ended" | "not_member" | null;

export function accessLossOf(error: unknown): AccessLoss {
  if (!(error instanceof ApiError)) {
    return null;
  }
  if (error.status === 401) {
    return "session_ended";
  }
  if (error.status === 403 && error.code === "not_member" && error.wasOrganizationMember !== false) {
    return "not_member";
  }
  return null;
}
