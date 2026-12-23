import createClient from "openapi-fetch";

import type { BaseFetch } from "@/lib/api/csrf-fetch";
import { KNOWN_ERROR_CODES } from "@/lib/api/error-codes";
import { toApiError } from "@/lib/api/errors";
import { retryAfterMs } from "@/lib/api/retry-after";
import type { paths } from "@/lib/api/schema.gen";
import { type CacheEpoch, StaleEpochError } from "@/lib/query/epoch";

/** Typed client generated from the contract (docs/contracts/api.openapi.yaml). */
export type ApiClient = ReturnType<typeof createClient<paths>>;

interface OrganizationMembership {
  readonly isKnownMember: (organizationId: string) => boolean;
  /** Returns true if this success confirms membership predating a denial. */
  readonly confirm: (organizationId: string, startedAt: number) => boolean;
  readonly generation: () => number;
  readonly epoch: (organizationId: string) => CacheEpoch;
  readonly deny: (organizationId: string) => void;
}

// Response identity keeps the originating organization attached through unwrap,
// even if the form unmounts or the tab navigates while the request is in flight.
interface ResponseMembership {
  readonly isKnownMember: () => boolean;
  readonly deny: () => void;
  readonly assertCurrent: () => void;
}
const membershipOfResponse = new WeakMap<Response, ResponseMembership>();
const confirmBodyOfResponse = new WeakMap<Response, (data: unknown) => void>();

function confirmOrganizations(data: unknown, field: string, confirm: (organizationId: string) => boolean): void {
  if (typeof data !== "object" || data === null) return;
  const organizations: unknown = (data as Record<string, unknown>)[field];
  if (!Array.isArray(organizations)) return;
  let isStale = false;
  for (const organization of organizations as unknown[]) {
    if (typeof organization === "object" && organization !== null && "id" in organization && typeof organization.id === "string") {
      isStale = confirm(organization.id) || isStale;
    }
  }
  if (isStale) throw new StaleEpochError();
}

/** `baseUrl` is `/api` on the dashboard's origin; tests outside a browser pass an absolute one. */
export function createApiClient(fetchImpl: BaseFetch, baseUrl = "/api", membership?: OrganizationMembership): ApiClient {
  return createClient<paths>({ baseUrl, fetch: async (request) => {
    const pathname = new URL(request.url).pathname;
    const organizationId = /\/v1\/orgs\/([^/]+)(?:\/|$)/.exec(pathname)?.[1];
    const evidenceGeneration = membership?.generation() ?? 0;
    const epoch = organizationId === undefined ? undefined : membership?.epoch(organizationId);
    const startedAt = epoch?.current();
    const assertCurrent = () => {
      if (epoch?.current() !== startedAt) throw new StaleEpochError();
    };
    const response = await fetchImpl(request);
    if (organizationId !== undefined && membership !== undefined) {
      if (response.ok) {
        // Even stale success proves prior membership and can resolve a denial
        // that arrived first. Confirm before discarding its private payload.
        if (membership.confirm(organizationId, evidenceGeneration)) throw new StaleEpochError();
        assertCurrent();
      }
      // Evaluate when consumed: a concurrent session query may have confirmed
      // membership since this request started. Never infer it from the URL alone.
      membershipOfResponse.set(response, {
        isKnownMember: () => membership.isKnownMember(organizationId),
        deny: () => membership.deny(organizationId),
        assertCurrent,
      });
    } else if (response.ok && membership !== undefined && request.method === "GET") {
      const field = pathname.endsWith("/session") ? "organizations" : pathname.endsWith("/v1/orgs") ? "items" : null;
      if (field !== null) confirmBodyOfResponse.set(response, (data) => confirmOrganizations(data, field, (id) => membership.confirm(id, evidenceGeneration)));
    }
    return response;
  } });
}

interface FetchResult<T> {
  readonly data?: T;
  readonly error?: unknown;
  readonly response: Response;
}

/**
 * Returns the body of a 2xx answer or throws ApiError with the contract code.
 * A 204 has no body; its `data` is `undefined`, which the generated type of
 * such an operation already says.
 */
export function unwrap<T>(result: FetchResult<T>): T {
  const membership = membershipOfResponse.get(result.response);
  if (result.response.ok) {
    confirmBodyOfResponse.get(result.response)?.(result.data);
    // Parsing/consumption may also have been delayed past the denial.
    membership?.assertCurrent();
    return result.data as T;
  }
  const error = toApiError(result.response.status, result.error, KNOWN_ERROR_CODES, retryAfterMs(result.response.headers.get("Retry-After")), membership?.isKnownMember());
  if (error.status === 403 && error.code === "not_member") membership?.deny();
  throw error;
}
