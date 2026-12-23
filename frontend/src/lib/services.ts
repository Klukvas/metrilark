"use client";

import { MutationCache, QueryCache, QueryClient } from "@tanstack/react-query";
import { createContext, use } from "react";

import { createApiClient, unwrap, type ApiClient } from "@/lib/api/client";
import { createCsrfFetch, type BaseFetch } from "@/lib/api/csrf-fetch";
import { accessLossOf, ApiError } from "@/lib/api/errors";
import { createReadRetryFetch } from "@/lib/api/read-retry";
import { baseFetch } from "@/lib/api/transport";
import type { components } from "@/lib/api/schema.gen";
import { CacheEpoch, StaleEpochError } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import { handleAccessLoss, type AccessLossReason } from "@/lib/session/access-loss";
import { announce } from "@/lib/session/broadcast";

/** Per-tab client services: one API client, one cache, one generation counter. */
export interface AppServices {
  readonly api: ApiClient;
  readonly queryClient: QueryClient;
  readonly epoch: CacheEpoch;
  /** Token for `X-CSRF-Token`, updated from every `GET /api/session` answer. */
  readonly csrfTokenRef: { current: string | null };
  /** `lostOrganizationId` comes only with another tab's notice (see `SessionNotice`). */
  readonly loseAccess: (reason: AccessLossReason, fromOtherTab?: boolean, lostOrganizationId?: string) => void;
}

export const ServicesContext = createContext<AppServices | null>(null);

export function useServices(): AppServices {
  const services = use(ServicesContext);
  if (services === null) {
    throw new Error("useServices must be used inside <Providers>");
  }
  return services;
}

const MAX_RETRIES = 2;

export function createServices(fetchImpl: BaseFetch = baseFetch, baseUrl = "/api"): AppServices {
  const epoch = new CacheEpoch();
  const csrfTokenRef: { current: string | null } = { current: null };
  let isLeaving = false;
  let knownOrganizations = new Set<string>();
  const organizationEpochs = new Map<string, CacheEpoch>();
  const deniedOrganizations = new Set<string>();
  const membershipDenialEpochs = new Map<string, number>();
  const evidenceEpoch = new CacheEpoch();

  const organizationEpoch = (organizationId: string): CacheEpoch => {
    let generation = organizationEpochs.get(organizationId);
    if (generation === undefined) {
      generation = new CacheEpoch();
      organizationEpochs.set(organizationId, generation);
    }
    return generation;
  };

  const loseAccess = (reason: AccessLossReason, fromOtherTab = false, lostOrganizationId?: string): void => {
    // Several failing queries can report the same loss; act once.
    if (isLeaving) {
      return;
    }
    isLeaving = true;
    void handleAccessLoss(
      reason,
      {
        queryClient, epoch, announce, navigate: (path) => window.location.replace(path), currentPath: `${window.location.pathname}${window.location.search}`,
        isDeniedOrganization: (organizationId) => deniedOrganizations.has(organizationId),
      },
      lostOrganizationId === undefined ? { fromOtherTab } : { fromOtherTab, lostOrganizationId },
    );
  };

  const onApiError = (error: unknown): void => {
    const loss = accessLossOf(error);
    if (loss !== null) {
      loseAccess(loss);
    }
  };

  const confirmMembership = (organizationId: string, startedAt = evidenceEpoch.current()): boolean => {
    knownOrganizations = new Set([...knownOrganizations, organizationId]);
    const deniedAt = membershipDenialEpochs.get(organizationId);
    const isStale = deniedAt !== undefined && startedAt <= deniedAt;
    // Old evidence can expose a real revocation only until a request started
    // after the denial confirms restored membership. Keep the data fence even
    // then: pre-denial payloads must never enter the restored cache.
    if (isStale) {
      if (deniedOrganizations.has(organizationId)) loseAccess("not_member");
    } else {
      deniedOrganizations.delete(organizationId);
    }
    return isStale;
  };

  const queryClient = new QueryClient({
    // Reads and writes alike: a 401 or 403 `not_member` on a mutation ends
    // the session or the organization just as on a query.
    queryCache: new QueryCache({ onError: onApiError }),
    mutationCache: new MutationCache({ onError: onApiError }),
    defaultOptions: {
      queries: {
        staleTime: 30_000,
        gcTime: 5 * 60_000,
        refetchOnWindowFocus: true,
        retry: (failureCount, error) =>
          !(error instanceof StaleEpochError) && !(error instanceof ApiError) && accessLossOf(error) === null && failureCount < MAX_RETRIES,
      },
      mutations: { retry: false },
    },
  });

  // Keep positive evidence for this services lifetime, including when a later
  // session response removes a revoked membership or a cache entry is evicted.
  queryClient.getQueryCache().subscribe((event) => {
    if (event.type !== "updated" || event.action.type !== "success") return;
    const key: unknown = event.query.queryKey;
    if (!Array.isArray(key) || key.length !== 1) return;
    if (key[0] === "session") {
      const session = queryClient.getQueryData<components["schemas"]["CurrentSession"]>(queryKeys.session());
      session?.organizations.forEach((organization) => confirmMembership(organization.id));
    } else if (key[0] === "organizations") {
      const organizations = queryClient.getQueryData<components["schemas"]["OrganizationSummaryList"]>(["organizations"]);
      organizations?.items.forEach((organization) => confirmMembership(organization.id));
    }
  });

  const refreshCsrfToken = async (signal?: AbortSignal): Promise<string | null> => {
    const generation = epoch.current();
    try {
      signal?.throwIfAborted();
      // Read outside the shared query until the originating request is still
      // current. A cancelled mail-link action must not populate session cache.
      const session = unwrap(await api.GET("/session", { ...(signal === undefined ? {} : { signal }) }));
      signal?.throwIfAborted();
      if (isLeaving || generation !== epoch.current()) return null;
      queryClient.setQueryData(queryKeys.session(), session);
      csrfTokenRef.current = session.csrf_token;
      return csrfTokenRef.current;
    } catch (error) {
      if (!signal?.aborted) onApiError(error);
      return null;
    }
  };

  const api: ApiClient = createApiClient(
    createCsrfFetch({ baseFetch: createReadRetryFetch(fetchImpl), getCsrfToken: () => csrfTokenRef.current, refreshCsrfToken }),
    baseUrl,
    {
      isKnownMember: (organizationId) => knownOrganizations.has(organizationId),
      confirm: confirmMembership,
      generation: () => evidenceEpoch.current(),
      epoch: organizationEpoch,
      deny: (organizationId) => {
        // This fence is organization-scoped: a foreign link must not cancel
        // unrelated work, but earlier answers for this organization are stale.
        organizationEpoch(organizationId).advance();
        membershipDenialEpochs.set(organizationId, evidenceEpoch.current());
        deniedOrganizations.add(organizationId);
        evidenceEpoch.advance();
      },
    },
  );

  return { api, queryClient, epoch, csrfTokenRef, loseAccess };
}
