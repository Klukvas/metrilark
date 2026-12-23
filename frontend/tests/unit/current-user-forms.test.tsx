// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState, type ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";

import { EmailChangeForm } from "@/components/account/profile-forms";
import { OrganizationCreate } from "@/components/management/organization-create";
import { ORGANIZATION_TRIAL_TEXT } from "@/components/management/organization-queries";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient, unwrap } from "@/lib/api/client";
import type { BaseFetch } from "@/lib/api/csrf-fetch";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, useServices, type AppServices } from "@/lib/services";
import { mockSession } from "../../fixtures/dto/session";

afterEach(cleanup);

function setup(children: ReactNode, fetcher: BaseFetch) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>);
}

it.each([true, false])("uses CurrentUser.trial_available=%s before organization creation", async (trialAvailable) => {
  const fetcher = vi.fn<BaseFetch>().mockResolvedValue(Response.json({ ...mockSession, user: { ...mockSession.user, trial_available: trialAvailable } }));
  setup(<OrganizationCreate />, fetcher);
  await screen.findByText(trialAvailable ? ORGANIZATION_TRIAL_TEXT.available : ORGANIZATION_TRIAL_TEXT.unavailable);
  expect(screen.queryByText(trialAvailable ? ORGANIZATION_TRIAL_TEXT.unavailable : ORGANIZATION_TRIAL_TEXT.available)).toBeNull();
  expect(screen.getByRole("button", { name: "Создать организацию" })).toBeTruthy();
});

it.each([true, false])("shows email cancellation only for email_change_pending=%s", (pending) => {
  setup(<EmailChangeForm user={{ ...mockSession.user, email_change_pending: pending }} onChanged={vi.fn().mockResolvedValue(undefined)} />, vi.fn<BaseFetch>());
  expect(screen.queryByRole("button", { name: "Отменить смену email" }) !== null).toBe(pending);
});

function EmailChangeWithRefresh() {
  const { api } = useServices();
  const [user, setUser] = useState({ ...mockSession.user, email_change_pending: false });
  return <EmailChangeForm user={user} onChanged={async () => { setUser(unwrap(await api.GET("/me"))); }} />;
}

it("shows cancellation immediately after an accepted request and clears it after cancellation", async () => {
  const fetcher = vi.fn<BaseFetch>()
    .mockResolvedValueOnce(new Response(null, { status: 202 }))
    .mockResolvedValueOnce(Response.json({ ...mockSession.user, email_change_pending: true }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json({ ...mockSession.user, email_change_pending: false }));
  setup(<EmailChangeWithRefresh />, fetcher);
  fireEvent.change(screen.getByLabelText("Новый email"), { target: { value: "new@example.test" } });
  fireEvent.click(screen.getByRole("button", { name: "Отправить письмо подтверждения" }));
  await waitFor(() => expect(fetcher).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(screen.queryByRole("button", { name: "Отменить смену email" }) !== null).toBe(true));
  fireEvent.click(screen.getByRole("button", { name: "Отменить смену email" }));
  await screen.findByText("Смена email отменена. Прежние ссылки больше не действуют.");
  await waitFor(() => expect(screen.queryByRole("button", { name: "Отменить смену email" })).toBeNull());
  expect(fetcher.mock.calls.map(([request]) => request.method)).toEqual(["POST", "GET", "DELETE", "GET"]);
});
