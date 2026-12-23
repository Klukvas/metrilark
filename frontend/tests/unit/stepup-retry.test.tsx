// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { ActionFeedback } from "@/components/management/ui";
import { StepUpProvider } from "@/lib/actions/step-up";
import { useAction } from "@/lib/actions/use-action";
import { createApiClient, unwrap } from "@/lib/api/client";
import { createCsrfFetch } from "@/lib/api/csrf-fetch";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, useServices, type AppServices } from "@/lib/services";

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(cleanup);

function deferred<T>() {
  let resolve: (value: T) => void = () => undefined;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

function OrganizationNameForm({ name = "Renamed after step-up", label = "Сохранить название" }: { readonly name?: string; readonly label?: string }) {
  const { api } = useServices();
  const action = useAction();
  return <form onSubmit={(event) => {
    event.preventDefault();
    void action.run(async () => {
      unwrap(await api.PATCH("/v1/orgs/{org_id}", { params: { path: { org_id: "org_01j3tw4000e00800000000005h" } }, body: { name } }));
    });
  }}><button disabled={action.pending}>{label}</button><ActionFeedback action={action} /></form>;
}

it("keeps the dialog busy until the explicitly repeated mutation reaches the transport and completes", async () => {
  const dispatch = deferred<void>();
  const response = deferred<Response>();
  const retryReachedTransport = deferred<void>();
  let patchAttempts = 0;
  let receivedPatches = 0;
  const fetcher = vi.fn(async (request: Request) => {
    if (new URL(request.url).pathname === "/api/auth/reauth") return Response.json({ reauth_at: "2026-11-14T12:00:00Z", valid_until: "2026-11-14T12:10:00Z" });
    patchAttempts += 1;
    if (patchAttempts === 1) {
      receivedPatches += 1;
      return Response.json({ code: "reauth_required", message: "reauth" }, { status: 403 });
    }
    await dispatch.promise;
    receivedPatches += 1;
    retryReachedTransport.resolve();
    return response.promise;
  });
  const queryClient = new QueryClient();
  const loseAccess = vi.fn();
  const api = createApiClient(createCsrfFetch({ baseFetch: fetcher, getCsrfToken: () => "csrf", refreshCsrfToken: () => Promise.resolve("csrf") }), "https://app.test/api");
  const services: AppServices = { api, queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: "csrf" }, loseAccess };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider><OrganizationNameForm /></StepUpProvider></QueryClientProvider></ServicesContext>);

  fireEvent.click(screen.getByRole("button", { name: "Сохранить название" }));
  await screen.findByRole("dialog");
  fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "a valid current password" } });
  fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
  await screen.findByText("Пароль подтверждён. Повторите исходное действие.");
  expect(receivedPatches).toBe(1);

  await act(async () => {
    const repeat = screen.getByRole("button", { name: "Повторить" });
    fireEvent.click(repeat); fireEvent.click(repeat);
    await Promise.resolve();
  });
  expect(screen.queryByRole("dialog")).not.toBeNull();
  expect(screen.getByRole("button", { name: "Повторяем…" }).getAttribute("aria-disabled")).toBe("true");
  expect(receivedPatches).toBe(1);
  fireEvent.click(screen.getByRole("button", { name: "Закрыть диалог" }));
  expect(screen.queryByRole("dialog")).not.toBeNull();

  await act(async () => { dispatch.resolve(); await retryReachedTransport.promise; });
  expect(receivedPatches).toBe(2);
  expect(patchAttempts).toBe(2);
  expect(screen.queryByRole("dialog")).not.toBeNull();
  expect(screen.getByRole("button", { name: "Сохранить название" }).hasAttribute("disabled")).toBe(true);

  await act(async () => { response.resolve(new Response(null, { status: 204 })); await Promise.resolve(); });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(receivedPatches).toBe(2);
  expect(loseAccess).not.toHaveBeenCalled();
  expect(queryClient.getMutationCache().getAll()).toHaveLength(0);
});

it("does not close a newer in-flight step-up retry when an earlier retry completes", async () => {
  const firstResponse = deferred<Response>();
  const secondChallenge = deferred<Response>();
  const secondResponse = deferred<Response>();
  const attempts = { first: 0, second: 0 };
  const fetcher = vi.fn(async (request: Request) => {
    if (new URL(request.url).pathname === "/api/auth/reauth") return Response.json({ reauth_at: "2026-11-14T12:00:00Z", valid_until: "2026-11-14T12:10:00Z" });
    const body: unknown = await request.json();
    if (typeof body !== "object" || body === null || !("name" in body)) throw new Error("Missing organization name");
    if (body.name === "first") {
      attempts.first += 1;
      return attempts.first === 1 ? Response.json({ code: "reauth_required", message: "reauth" }, { status: 403 }) : firstResponse.promise;
    }
    attempts.second += 1;
    return attempts.second === 1 ? secondChallenge.promise : secondResponse.promise;
  });
  const queryClient = new QueryClient();
  const loseAccess = vi.fn();
  const api = createApiClient(createCsrfFetch({ baseFetch: fetcher, getCsrfToken: () => "csrf", refreshCsrfToken: () => Promise.resolve("csrf") }), "https://app.test/api");
  const services: AppServices = { api, queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: "csrf" }, loseAccess };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider><OrganizationNameForm name="first" label="Первое действие" /><OrganizationNameForm name="second" label="Второе действие" /></StepUpProvider></QueryClientProvider></ServicesContext>);

  fireEvent.click(screen.getByRole("button", { name: "Первое действие" }));
  fireEvent.click(screen.getByRole("button", { name: "Второе действие" }));
  await screen.findByRole("dialog");
  fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "a valid current password" } });
  fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
  await screen.findByText("Пароль подтверждён. Повторите исходное действие.");
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Повторить" })); await Promise.resolve(); });
  expect(attempts).toEqual({ first: 2, second: 1 });

  await act(async () => { secondChallenge.resolve(Response.json({ code: "reauth_required", message: "reauth" }, { status: 403 })); await Promise.resolve(); });
  expect(screen.getByLabelText<HTMLInputElement>("Пароль").value).toBe("");
  fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "a valid current password" } });
  fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
  await screen.findByText("Пароль подтверждён. Повторите исходное действие.");
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Повторить" })); await Promise.resolve(); });
  expect(attempts).toEqual({ first: 2, second: 2 });

  await act(async () => { firstResponse.resolve(new Response(null, { status: 204 })); await Promise.resolve(); });
  expect(screen.queryByRole("dialog")).not.toBeNull();
  expect(screen.getByRole("button", { name: "Повторяем…" }).getAttribute("aria-disabled")).toBe("true");
  expect(screen.getByRole("button", { name: "Первое действие" }).hasAttribute("disabled")).toBe(false);
  expect(screen.getByRole("button", { name: "Второе действие" }).hasAttribute("disabled")).toBe(true);

  await act(async () => { secondResponse.resolve(new Response(null, { status: 204 })); await Promise.resolve(); });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.getByRole("button", { name: "Второе действие" }).hasAttribute("disabled")).toBe(false);
  expect(attempts).toEqual({ first: 2, second: 2 });
  expect(loseAccess).not.toHaveBeenCalled();
});

it("D-2: «Подтвердить» is announced and focus lands on «Повторить» instead of dropping to the page", async () => {
  const fetcher = vi.fn((request: Request) => Promise.resolve(new URL(request.url).pathname === "/api/auth/reauth"
    ? Response.json({ reauth_at: "2026-11-14T12:00:00Z", valid_until: "2026-11-14T12:10:00Z" })
    : Response.json({ code: "reauth_required", message: "reauth" }, { status: 403 })));
  const queryClient = new QueryClient();
  const api = createApiClient(createCsrfFetch({ baseFetch: fetcher, getCsrfToken: () => "csrf", refreshCsrfToken: () => Promise.resolve("csrf") }), "https://app.test/api");
  const services: AppServices = { api, queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: "csrf" }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider><OrganizationNameForm /></StepUpProvider></QueryClientProvider></ServicesContext>);

  fireEvent.click(screen.getByRole("button", { name: "Сохранить название" }));
  const dialog = await screen.findByRole("dialog");
  const announcer = within(dialog).getAllByRole("status")[0];
  expect(announcer?.textContent).toBe("");
  fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "a valid current password" } });
  fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
  await screen.findByText("Пароль подтверждён. Повторите исходное действие.");
  expect(announcer?.textContent).toBe("Пароль принят.");
  expect(within(dialog).getAllByRole("status")).toHaveLength(1);
  // N-1: the hidden region sits directly in the (positioned) dialog; N-2: the focused button shows its ring on plain :focus.
  expect(announcer?.parentElement?.tagName).toBe("DIALOG");
  expect(screen.getByRole("button", { name: "Повторить" }).className).toContain("focus:outline-focus");
  expect(document.activeElement).toBe(screen.getByRole("button", { name: "Повторить" }));
});
