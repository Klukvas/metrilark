// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import { TeamInvitations } from "@/components/management/team-invitations";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

afterEach(cleanup);

it.each([
  ["Alice+Tag@example.com", "Alice+Tag@example.com"],
  ["Alice+Tag@xn--bcher-kva.de", "Alice+Tag@bücher.de"],
  [null, null],
])("shows server invitation forms in team: %s / %s", async (email, emailDisplay) => {
  const invitation = { id: "inv_fixture", email, email_display: emailDisplay, role: "viewer", state: "revoked", delivery: "sent", created_at: "2026-11-14T00:00:00Z", expires_at: "2026-11-21T00:00:00Z" } satisfies components["schemas"]["Invitation"];
  const fetcher = vi.fn(() => Promise.resolve(Response.json({ items: [invitation] })));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider><TeamInvitations organizationId="org_fixture" /></StepUpProvider></QueryClientProvider></ServicesContext>);
  const primary = await screen.findByText((_, node) => node?.tagName === "P" && node.textContent === `Адрес получателя: ${emailDisplay ?? "Адрес больше не хранится"}`);
  expect(primary.textContent).toContain(emailDisplay ?? "Адрес больше не хранится");
  if (email === emailDisplay) {
    expect(screen.queryByText(/адрес отправки:/)).toBeNull();
    if (email !== null) expect(screen.getAllByText(email, { exact: false })).toHaveLength(1);
  } else {
    expect(screen.getByText(`адрес отправки: ${email}`).textContent).toContain(email);
  }
});
