// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import { StepUpProvider } from "@/lib/actions/step-up";
import { useAction } from "@/lib/actions/use-action";
import { createApiClient, unwrap } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { handleAccessLoss, type AccessLossReason } from "@/lib/session/access-loss";
import { ServicesContext, useServices, type AppServices } from "@/lib/services";

afterEach(() => { cleanup(); window.history.replaceState(null, "", "/"); });

function ProfileForm() {
  const action = useAction();
  const { api } = useServices();
  return <form onSubmit={(event) => {
    event.preventDefault();
    void action.run(async () => { unwrap(await api.PATCH("/me", { body: { name: "Updated name" } })); });
  }}><button disabled={action.pending}>Сохранить имя</button></form>;
}

it.each([
  [401, "unauthorized", "/login", "/account"],
  [403, "not_member", "/", "/account"],
  [401, "unauthorized", "/login", "/login"],
  [403, "not_member", "/", "/login"],
] as const)("clears private caches on late %s %s after unmount and navigation to %s (%s)", async (status, code, destination, nextPath) => {
  window.history.replaceState(null, "", "/account");
  let finish: (response: Response) => void = () => undefined;
  const fetcher = vi.fn(() => new Promise<Response>((resolve) => { finish = resolve; }));
  const queryClient = new QueryClient();
  queryClient.setQueryData(["account", "profile"], { name: "Private cached profile" });
  const epoch = new CacheEpoch();
  const navigate = vi.fn();
  const announce = vi.fn();
  const loseAccess = vi.fn((reason: AccessLossReason) => { void handleAccessLoss(reason, { queryClient, epoch, navigate, announce }); });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch, csrfTokenRef: { current: null }, loseAccess };
  const view = render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider><ProfileForm /></StepUpProvider></QueryClientProvider></ServicesContext>);
  fireEvent.click(screen.getByRole("button", { name: "Сохранить имя" }));
  expect(fetcher).toHaveBeenCalledTimes(1);
  view.unmount();
  window.history.replaceState(null, "", nextPath);
  await act(async () => { finish(Response.json({ code, message: "Access revoked" }, { status })); await Promise.resolve(); });
  await waitFor(() => expect(navigate).toHaveBeenCalledWith(destination));
  expect(queryClient.getQueryCache().getAll()).toHaveLength(0);
  expect(epoch.current()).toBe(1);
  expect(announce).toHaveBeenCalledTimes(1);
});
