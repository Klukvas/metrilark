// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import { mockSession } from "../../fixtures/dto/session";
import { HomeRedirect } from "@/app/home-redirect";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { CacheEpoch } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import { ServicesContext, type AppServices } from "@/lib/services";

const router = vi.hoisted(() => ({ replace: vi.fn() }));
vi.mock("next/navigation", () => ({ useRouter: () => router }));
afterEach(() => { cleanup(); vi.clearAllMocks(); });

function openHome(organizations: components["schemas"]["OrganizationSummary"][]) {
  const session = { ...mockSession, organizations };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  queryClient.setQueryData(queryKeys.session(), session);
  const services: AppServices = { api: createApiClient(() => Promise.resolve(Response.json(session)), "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><HomeRedirect /></QueryClientProvider></ServicesContext>);
}

it("opens the first active organization", async () => {
  openHome(mockSession.organizations);
  await waitFor(() => expect(router.replace).toHaveBeenCalledWith(`/o/${mockSession.organizations[0]?.id}/projects`));
});
it("keeps the deletion cancellation path reachable when the only organization is deleting", async () => {
  const organization = mockSession.organizations[0];
  if (!organization) throw new Error("Organization fixture missing");
  openHome([{ ...organization, lifecycle_state: "deleting.scheduled" }]);
  await waitFor(() => expect(router.replace).toHaveBeenCalledWith(`/o/${organization.id}/settings`));
  expect(router.replace).not.toHaveBeenCalledWith("/organizations/new");
});
it("offers creation only when there are no organizations", async () => {
  openHome([]);
  await waitFor(() => expect(router.replace).toHaveBeenCalledWith("/organizations/new"));
});
