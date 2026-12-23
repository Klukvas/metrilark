// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import type * as Navigation from "next/navigation";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { SessionsSection } from "@/components/account/security-lists";
import { KeyManagement } from "@/components/management/key-view";
import { ProjectManagement } from "@/components/management/project-list";
import { TeamInvitations } from "@/components/management/team-invitations";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { keepOrganizationData } from "@/lib/billing/billing-actions";
import { useUsage } from "@/lib/billing/billing-queries";
import { createExport, useExports } from "@/lib/exports/export-queries";
import { ACTIVE_CHECK_INTERVAL_MS, diagnosticsPollInterval } from "@/lib/integration/diagnostics-polling";
import { issueDiagnosticToken } from "@/lib/integration/integration-queries";
import { useDiagnostics } from "@/lib/queries";
import { CacheEpoch } from "@/lib/query/epoch";
import type { ProjectScope } from "@/lib/query/keys";
import { ServicesContext, type AppServices } from "@/lib/services";

import { mockSessions } from "../../fixtures/dto/auth-management";
import { heldFetch } from "./support/held-read";

/**
 * Each screen that writes and then reads its list again: when the list's first
 * read is still in flight during the write, the screen ends with the read asked
 * after the write, not with the one asked before it (`refreshAfterWrite`).
 */

// The project settings tabs read the query; outside the App Router it is empty.
vi.mock("next/navigation", async (importOriginal) => ({ ...await importOriginal<typeof Navigation>(), useSearchParams: () => new URLSearchParams() }));

beforeEach(() => {
  // jsdom has no modal dialogs.
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const ORG = "org_fixture";
const PROJECT = "prj_fixture";
const SCOPE: ProjectScope = { organizationId: ORG, projectId: PROJECT, environment: "production" };

type Held = ReturnType<typeof heldFetch>;

function harness(held: Held) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(held.fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const invalidated = vi.spyOn(queryClient, "invalidateQueries");
  const wrapper = ({ children }: { readonly children: ReactNode }) =>
    <ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>;
  /** Lets the first read answer only after the write has marked the list stale, as in the live run. */
  const releaseAfterTheWrite = async () => {
    await waitFor(() => { expect(invalidated).toHaveBeenCalled(); });
    held.releaseFirst();
  };
  return { services, wrapper, releaseAfterTheWrite };
}

const firstReadAsked = async (held: Held) => { await waitFor(() => { expect(held.state.reads).toBe(1); }); };

describe("a write while the list's first read is in flight", () => {
  it("«Выйти везде»: the revoked sessions leave the list", async () => {
    let sessions: readonly (typeof mockSessions.items)[number][] = mockSessions.items;
    const held = heldFetch("/me/sessions", () => ({ items: sessions }), () => new Response(null, { status: 204 }));
    const { wrapper, releaseAfterTheWrite } = harness(held);
    render(<SessionsSection userId="usr_fixture" />, { wrapper });
    await firstReadAsked(held);
    sessions = mockSessions.items.filter((session) => session.current);
    fireEvent.click(screen.getByRole("button", { name: "Выйти везде" }));
    await releaseAfterTheWrite();
    await screen.findByText("Остальные сессии завершены");
    await waitFor(() => { expect(screen.getAllByRole("button", { name: /^Завершить сессию/ })).toHaveLength(1); });
    expect(held.state.reads).toBe(2);
  });

  it("a backend key issued before the list loaded is listed", async () => {
    const backendKey = { id: "key_fixture", environment: "production", name: "Worker", prefix: "mlk_prod_sk_", display_suffix: "1234", scopes: ["ingest:write"], created_at: "2026-11-01T00:00:00Z", unused_90d: false };
    let keys: readonly (typeof backendKey)[] = [];
    const held = heldFetch("/keys", () => ({ items: keys }), () => Response.json({ key: backendKey, secret: "one-time-test-value" }, { status: 201 }));
    const { wrapper, releaseAfterTheWrite } = harness(held);
    render(<KeyManagement organizationId={ORG} projectId={PROJECT} canManage />, { wrapper });
    await firstReadAsked(held);
    keys = [backendKey];
    fireEvent.click(screen.getByRole("button", { name: "Выпустить ключ" }));
    fireEvent.change(screen.getByLabelText("Название ключа"), { target: { value: "Worker" } });
    fireEvent.click(screen.getByRole("button", { name: "Создать ключ" }));
    await releaseAfterTheWrite();
    expect(await screen.findByRole("heading", { level: 3, name: "Worker" })).toBeDefined();
    expect(held.state.reads).toBe(2);
  });

  it("an invitation sent before the list loaded is listed, not «Приглашений пока нет»", async () => {
    const invitation = { id: "inv_fixture", email: "colleague@example.com", email_display: "colleague@example.com", role: "viewer", state: "pending", delivery: "sent", created_at: "2026-11-14T00:00:00Z", expires_at: "2026-11-21T00:00:00Z" };
    let invitations: readonly (typeof invitation)[] = [];
    const held = heldFetch("/invitations", () => ({ items: invitations }), () => Response.json(invitation, { status: 201 }));
    const { wrapper, releaseAfterTheWrite } = harness(held);
    render(<TeamInvitations organizationId={ORG} />, { wrapper });
    await firstReadAsked(held);
    invitations = [invitation];
    fireEvent.change(screen.getByLabelText("Email приглашения"), { target: { value: invitation.email } });
    fireEvent.click(screen.getByRole("button", { name: "Отправить приглашение" }));
    await releaseAfterTheWrite();
    await screen.findByText((_, node) => node?.tagName === "P" && node.textContent === `Адрес получателя: ${invitation.email_display}`);
    expect(screen.queryByText(/Приглашений пока нет/)).toBeNull();
    expect(held.state.reads).toBe(2);
  });

  it("a project created before the list loaded is listed", async () => {
    const project = { id: PROJECT, organization_id: ORG, primary_goal_id: null, deletion: null, name: "Новый проект", timezone: "Europe/Kyiv", lifecycle_state: "active", registry_hold: null, created_at: "2026-11-01T00:00:00Z" };
    let projects: readonly (typeof project)[] = [];
    const held = heldFetch(`/orgs/${ORG}/projects`, () => ({ items: projects }), (request) => {
      if (request.method === "POST") return Response.json(project, { status: 201 });
      const { pathname } = new URL(request.url);
      if (pathname.endsWith("/orgs")) return Response.json({ items: [{ id: ORG, name: "Организация", role: "owner", lifecycle_state: "active", registry_hold: null }] });
      return Response.json({ items: [] });
    });
    const { wrapper, releaseAfterTheWrite } = harness(held);
    render(<ProjectManagement organizationId={ORG} />, { wrapper });
    await firstReadAsked(held);
    projects = [project];
    fireEvent.change(await screen.findByRole("textbox", { name: "Название проекта" }), { target: { value: project.name } });
    fireEvent.change(screen.getByLabelText("Часовой пояс"), { target: { value: project.timezone } });
    fireEvent.click(screen.getByRole("button", { name: "Создать проект" }));
    await releaseAfterTheWrite();
    // Each row of the list links to its project's connection.
    expect(await screen.findByRole("link", { name: "Подключение" })).toBeDefined();
    expect(held.state.reads).toBe(2);
  });

  it("an export started before the list loaded is listed", async () => {
    let marker = "before";
    const held = heldFetch("/exports", () => ({ items: [], next_cursor: null, marker }), () => Response.json({ id: "exp_fixture", state: "queued" }, { status: 202 }));
    const { services, wrapper, releaseAfterTheWrite } = harness(held);
    const { result } = renderHook(() => useExports(ORG), { wrapper });
    await firstReadAsked(held);
    marker = "after";
    const written = createExport(services, SCOPE, {} as Parameters<typeof createExport>[2]);
    await releaseAfterTheWrite();
    await written;
    await waitFor(() => { expect((result.current.data?.pages[0] as { marker?: string } | undefined)?.marker).toBe("after"); });
    expect(held.state.reads).toBe(2);
  });

  it("the usage after «Сохранить данные» is the one read after it", async () => {
    let marker = "before";
    const held = heldFetch("/usage", () => ({ marker }), () => Response.json({ state: "active" }));
    const { services, wrapper, releaseAfterTheWrite } = harness(held);
    const { result } = renderHook(() => useUsage(ORG), { wrapper });
    await firstReadAsked(held);
    marker = "after";
    const written = keepOrganizationData(services, ORG);
    await releaseAfterTheWrite();
    await written;
    await waitFor(() => { expect((result.current.data as { marker?: string } | undefined)?.marker).toBe("after"); });
    expect(held.state.reads).toBe(2);
  });

  it("a diagnostic token issued before the status loaded is watched every 5 s at once", async () => {
    const check = { source_class: "public_browser", expires_at: "2026-11-14T10:15:00Z" };
    let activeChecks: readonly (typeof check)[] = [];
    const held = heldFetch("/diagnostics", () => ({ status: "waiting", reason_code: null, active_checks: activeChecks, next_steps: [] }), () => Response.json({ token: "diag-test-value" }, { status: 201 }));
    const { services, wrapper, releaseAfterTheWrite } = harness(held);
    const { result } = renderHook(() => useDiagnostics(SCOPE, true), { wrapper });
    await firstReadAsked(held);
    activeChecks = [check];
    await issueDiagnosticToken(services, SCOPE, "public_browser");
    await releaseAfterTheWrite();
    await waitFor(() => { expect(result.current.query.data?.active_checks).toHaveLength(1); });
    expect(diagnosticsPollInterval(result.current.query.data)).toBe(ACTIVE_CHECK_INTERVAL_MS);
    expect(held.state.reads).toBe(2);
  });
});
