// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { createApiClient } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { issueDiagnosticToken, rotatePublicId, useEnvironments, useProjectDomains } from "@/lib/integration/integration-queries";
import { CacheEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectScope } from "@/lib/query/keys";
import { useDiagnostics } from "@/lib/queries";
import { ServicesContext, type AppServices } from "@/lib/services";
import { useProjectSettings } from "@/lib/settings/settings-queries";

import { diagnostics } from "../../fixtures/dto/diagnostics";
import { productionBrowserToken, stagingServerToken } from "../../fixtures/dto/diagnostic-token";
import { environmentsRotated } from "../../fixtures/dto/environments-rotated";
import { errors } from "../../fixtures/dto/errors";
import { settingsWithThreeDomains } from "../../fixtures/dto/project-settings-domains";

afterEach(() => { cleanup(); });

const SCOPE: ProjectScope = { organizationId: "org_01j3tw4000e00800000000005h", projectId: "prj_01j3tw4000e008000000000051", environment: "production" };
const PROJECT_PATH = `/api/v1/orgs/${SCOPE.organizationId}/projects/${SCOPE.projectId}`;
const accepted = diagnostics.cases.find((item) => item.id === "diag-accepted-with-sdk-versions")?.response;
if (!accepted) throw new Error("Missing diagnostics fixture");

interface Sent {
  readonly method: string;
  readonly path: string;
  readonly body: unknown;
}

const caseById = (id: string) => {
  const found = errors.cases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing ${id}`);
  return found;
};

/** Answers by `METHOD path`; anything else is a 404. */
function setup(routes: Readonly<Record<string, () => Response>>) {
  const sent: Sent[] = [];
  const fetchImpl = vi.fn(async (request: Request) => {
    const url = new URL(request.url);
    const text = await request.text();
    sent.push({ method: request.method, path: url.pathname, body: text === "" ? undefined : JSON.parse(text) as unknown });
    const answer = routes[`${request.method} ${url.pathname}`];
    return answer ? answer() : Response.json({ code: "not_found", message: "Not found" }, { status: 404 });
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return { sent, services, queryClient, wrapper };
}

/** Everything both caches hold, as text: a token value must never be in it. */
function cachedText(queryClient: QueryClient): string {
  const queries = queryClient.getQueryCache().getAll().map((query) => ({ key: query.queryKey, data: query.state.data, error: query.state.error }));
  const mutations = queryClient.getMutationCache().getAll().map((mutation) => ({ variables: mutation.state.variables, data: mutation.state.data }));
  return JSON.stringify({ queries, mutations });
}

describe("useEnvironments", () => {
  it("reads the project's environments under the project key, not an environment's", async () => {
    const { sent, queryClient, wrapper } = setup({ [`GET ${PROJECT_PATH}/environments`]: () => Response.json(environmentsRotated) });
    const { result } = renderHook(() => useEnvironments(SCOPE), { wrapper });
    await waitFor(() => expect(result.current.data).toEqual(environmentsRotated));
    expect(sent).toEqual([{ method: "GET", path: `${PROJECT_PATH}/environments`, body: undefined }]);
    expect(queryClient.getQueryData(queryKeys.environments(SCOPE))).toEqual(environmentsRotated);
    expect(queryKeys.environments(SCOPE)).toEqual(["org", SCOPE.organizationId, "project", SCOPE.projectId, "environments"]);
  });
});

describe("useProjectDomains", () => {
  it("takes the domains from the project settings and shares their cache entry", async () => {
    const { sent, wrapper } = setup({ [`GET ${PROJECT_PATH}/settings`]: () => Response.json(settingsWithThreeDomains, { headers: { ETag: "\"3\"" } }) });
    const { result } = renderHook(() => ({ domains: useProjectDomains(SCOPE), settings: useProjectSettings(SCOPE) }), { wrapper });
    await waitFor(() => expect(result.current.domains.data).toEqual(["example.com", "shop.example.org", "xn--80ak6aa92e.com"]));
    expect(result.current.settings.data?.etag).toBe("\"3\"");
    expect(sent).toHaveLength(1);
  });
});

describe("issueDiagnosticToken", () => {
  it("returns the token to the caller only, and asks for the diagnostics again", async () => {
    let diagnosticsAsked = 0;
    const { sent, services, queryClient, wrapper } = setup({
      [`POST ${PROJECT_PATH}/diagnostics/token`]: () => Response.json(productionBrowserToken, { status: 201, headers: { "Cache-Control": "no-store" } }),
      [`GET ${PROJECT_PATH}/diagnostics`]: () => { diagnosticsAsked += 1; return Response.json(accepted); },
    });
    const { result } = renderHook(() => useDiagnostics(SCOPE, true), { wrapper });
    await waitFor(() => expect(result.current.query.isSuccess).toBe(true));
    expect(diagnosticsAsked).toBe(1);

    const token = await issueDiagnosticToken(services, SCOPE, "public_browser");

    expect(token).toEqual(productionBrowserToken);
    expect(sent.find((item) => item.method === "POST")).toEqual({ method: "POST", path: `${PROJECT_PATH}/diagnostics/token`, body: { environment: "production", source_class: "public_browser" } });
    await waitFor(() => expect(diagnosticsAsked).toBe(2));
    expect(cachedText(queryClient)).not.toContain(productionBrowserToken.token);
  });

  it("asks for the environment of the scope and the source class given", async () => {
    const { sent, services } = setup({ [`POST ${PROJECT_PATH}/diagnostics/token`]: () => Response.json(stagingServerToken, { status: 201 }) });
    await expect(issueDiagnosticToken(services, { ...SCOPE, environment: "staging" }, "trusted_server")).resolves.toEqual(stagingServerToken);
    expect(sent[0]?.body).toEqual({ environment: "staging", source_class: "trusted_server" });
  });

  it("429: throws rate_limited with Retry-After and refreshes nothing", async () => {
    const limited = caseById("err-diag-token-rate-limited");
    const { sent, services, queryClient } = setup({
      [`POST ${PROJECT_PATH}/diagnostics/token`]: () => Response.json(limited.response, { status: limited.status, headers: limited.headers }),
    });
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    const refused = await issueDiagnosticToken(services, SCOPE, "public_browser").catch((error: unknown) => error);
    expect(refused).toBeInstanceOf(ApiError);
    expect(refused).toMatchObject({ status: 429, code: "rate_limited", retryAfterMs: 1_800_000 });
    expect(invalidate).not.toHaveBeenCalled();
    expect(sent).toHaveLength(1);
  });
});

describe("rotatePublicId", () => {
  it("rotates the environment of the scope and stores the new environment in the list", async () => {
    const [production, staging] = environmentsRotated.items;
    if (!production || !staging) throw new Error("Missing environments fixture");
    const before = { items: [{ ...production, public_id: "mlk_prod_pk_00000000000000000000000000tsp03gg", previous_public_id: null }, staging] };
    const { sent, services, queryClient } = setup({ [`POST ${PROJECT_PATH}/environments/production/rotate-public-id`]: () => Response.json(production) });
    queryClient.setQueryData(queryKeys.environments(SCOPE), before);

    await expect(rotatePublicId(services, SCOPE)).resolves.toEqual(production);

    expect(sent).toEqual([{ method: "POST", path: `${PROJECT_PATH}/environments/production/rotate-public-id`, body: undefined }]);
    expect(queryClient.getQueryData(queryKeys.environments(SCOPE))).toEqual({ items: [production, staging] });
  });
});
