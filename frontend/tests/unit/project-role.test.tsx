// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import { canManage, useOrganizationRole } from "@/lib/session/project-role";

import { MOCK_ORG_ID, MOCK_SECOND_ORG_ID, mockSession } from "../../fixtures/dto/session";

afterEach(cleanup);

type Role = components["schemas"]["Role"];
type OrganizationSummary = components["schemas"]["OrganizationSummary"];

function organizationWith(id: string, role: Role): OrganizationSummary {
  const base = mockSession.organizations.find((item) => item.id === id);
  if (!base) throw new Error(`Missing organization ${id}`);
  return { ...base, role };
}

/** `listOrganizations` answers `answer`; everything else is a 404. */
function setup(answer: () => Response) {
  const fetchImpl = vi.fn((request: Request) => Promise.resolve(new URL(request.url).pathname === "/api/v1/orgs" ? answer() : Response.json({ code: "not_found", message: "Нет." }, { status: 404 })));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return { fetchImpl, queryClient, wrapper };
}

describe("canManage: owner and admin manage, a viewer only reads", () => {
  it.each([["owner", true], ["admin", true], ["viewer", false], [null, false]] as const)("%s → %s", (role, expected) => {
    expect(canManage(role)).toBe(expected);
  });
});

describe("useOrganizationRole: the user's role in one organization, from the same list as the settings screen", () => {
  it("reads the role of the asked organization, not of another one", async () => {
    const { wrapper } = setup(() => Response.json({ items: [organizationWith(MOCK_ORG_ID, "viewer"), organizationWith(MOCK_SECOND_ORG_ID, "owner")] }));
    const viewer = renderHook(() => useOrganizationRole(MOCK_ORG_ID), { wrapper });
    await waitFor(() => expect(viewer.result.current).toBe("viewer"));
    const owner = renderHook(() => useOrganizationRole(MOCK_SECOND_ORG_ID), { wrapper });
    await waitFor(() => expect(owner.result.current).toBe("owner"));
  });

  it("is null while the list loads, when it fails and when the organization is not in it: nothing is managed by guess", async () => {
    const pending = Promise.withResolvers<Response>();
    const loading = setup(() => Response.json({ items: [] }));
    loading.fetchImpl.mockImplementationOnce(() => pending.promise);
    const { result } = renderHook(() => useOrganizationRole(MOCK_ORG_ID), { wrapper: loading.wrapper });
    expect(result.current).toBeNull();
    pending.resolve(Response.json({ items: [organizationWith(MOCK_SECOND_ORG_ID, "owner")] }));
    await waitFor(() => expect(loading.queryClient.getQueryState(["organizations"])?.status).toBe("success"));
    expect(result.current).toBeNull();

    const failing = setup(() => Response.json({ code: "internal_error", message: "Ошибка." }, { status: 500 }));
    const failed = renderHook(() => useOrganizationRole(MOCK_ORG_ID), { wrapper: failing.wrapper });
    await waitFor(() => expect(failing.queryClient.getQueryState(["organizations"])?.status).toBe("error"));
    expect(failed.result.current).toBeNull();
  });
});
