// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { KeyManagement } from "@/components/management/key-view";
import { readRole } from "@/components/management/team-view";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

const secret = "one-time-test-value";
const backendKey = { id: "key_fixture", environment: "production", name: "Worker", prefix: "mlk_prod_sk_", display_suffix: "1234", scopes: ["ingest:write"], created_at: "2026-11-01T00:00:00Z", unused_90d: true };

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(cleanup);

function setup({ denied = false, pending = false } = {}) {
  let finish: () => void = () => undefined;
  let created = false;
  const fetcher = vi.fn(async (request: Request) => {
    if (request.method === "POST") {
      if (pending) await new Promise<void>((resolve) => { finish = resolve; });
      created = true;
      return Response.json({ key: backendKey, secret }, { status: 201 });
    }
    return denied ? Response.json({ code: "insufficient_role", message: "denied" }, { status: 403 }) : Response.json({ items: created ? [backendKey] : [] });
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider><KeyManagement organizationId="org_fixture" projectId="prj_fixture" canManage={!denied} /></StepUpProvider></QueryClientProvider></ServicesContext>);
  return { queryClient, fetcher, finish: () => finish() };
}

function submitKey() {
  fireEvent.click(screen.getByRole("button", { name: "Выпустить ключ" }));
  fireEvent.change(screen.getByLabelText("Название ключа"), { target: { value: "Worker" } });
  fireEvent.click(screen.getByRole("button", { name: "Создать ключ" }));
}

describe("backend key secret lifetime", () => {
  it("shows the secret once, never caches it, and starts a fresh dialog after closing", async () => {
    const { queryClient } = setup();
    await screen.findByText("Ключей пока нет. Выпустите ключ для серверного сервиса выше.");
    submitKey();
    expect((await screen.findByTestId("backend-key-secret")).textContent).toBe(secret);
    await screen.findByText("mlk_prod_sk_…1234");
    expect(JSON.stringify(queryClient.getQueryCache().getAll().map((query) => query.state.data))).not.toContain(secret);
    expect(queryClient.getMutationCache().getAll()).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Я сохранил ключ" }));
    expect(screen.queryByText(secret)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Выпустить ключ" }));
    expect(screen.queryByTestId("backend-key-secret")).toBeNull();
    expect(screen.getByLabelText<HTMLInputElement>("Название ключа").value).toBe("");
  });
  it("ignores duplicate submits and does not show a late secret after the dialog closes", async () => {
    const { fetcher, finish } = setup({ pending: true });
    submitKey();
    const form = screen.getByLabelText("Название ключа").closest("form");
    if (form === null) throw new Error("Missing key form");
    fireEvent.submit(form);
    await waitFor(() => expect(fetcher.mock.calls.filter(([request]) => request.method === "POST")).toHaveLength(1));
    fireEvent.click(screen.getByRole("button", { name: "Закрыть диалог" }));
    await act(async () => { finish(); await Promise.resolve(); });
    await screen.findByText("mlk_prod_sk_…1234");
    expect(screen.queryByText(secret)).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
  });
  it("renders forbidden distinctly from an empty list and hides issuance controls for viewer", async () => {
    setup({ denied: true });
    await screen.findByText("Недостаточно прав");
    expect(screen.queryByRole("button", { name: "Выпустить ключ" })).toBeNull();
    expect(screen.queryByText("Ключей пока нет.")).toBeNull();
  });
});

describe("team identity and roles", () => {
  it("accepts only roles in the API contract", () => {
    expect(readRole("owner")).toBe("owner");
    expect(readRole("admin")).toBe("admin");
    expect(readRole("viewer")).toBe("viewer");
    expect(() => readRole("analyst")).toThrow();
  });
});
