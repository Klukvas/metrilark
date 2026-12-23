// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { OrganizationSettings } from "@/components/management/organization-settings";
import { HOLD_TEXT } from "@/components/reports/lifecycle-gate";
import { ProjectServiceFrame } from "@/components/settings/project-service-frame";
import { SettingsTabs } from "@/components/settings/settings-tabs";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { AuditScreen } from "../../src/app/o/[org]/settings/audit/audit-screen";
import { mockProjectsByOrg, mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";

/** The 4-13 assembly (S7): the settings tabs, the frame of the project's service screens and the owner's way to the audit. */

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const projectFixture = mockProjectsByOrg[ORG]?.items[0];
if (projectFixture === undefined) throw new Error("The shared projects fixture is missing");
const PROJECT = projectFixture.id;
const BASE = `/o/${ORG}/p/${PROJECT}`;
const HELD = { held_at: "2026-11-11T09:30:00Z" };

const navigation = vi.hoisted(() => ({ pathname: "/", search: "" }));
vi.mock("next/navigation", () => ({
  usePathname: () => navigation.pathname,
  useParams: () => ({ project: PROJECT }),
  useSearchParams: () => new URLSearchParams(navigation.search),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
}));
// The context bar has its own tests; here it would only add the project switcher's reads.
vi.mock("@/components/shell/context-bar", () => ({ ContextBar: () => null }));

interface Setup { readonly role?: string; readonly isProjectHeld?: boolean; readonly isOrganizationHeld?: boolean }

function setup({ role = "owner", isProjectHeld = false, isOrganizationHeld = false }: Setup = {}) {
  const paths: string[] = [];
  const organization = { ...mockSession.organizations[0], role, registry_hold: isOrganizationHeld ? HELD : null };
  const fetchImpl = vi.fn((request: Request) => {
    const path = new URL(request.url).pathname.replace(/^\/api/, "");
    paths.push(path);
    if (path === "/session") return Promise.resolve(Response.json({ ...mockSession, organizations: [organization] }));
    if (path === "/v1/orgs") return Promise.resolve(Response.json({ items: [organization] }));
    if (path === `/v1/orgs/${ORG}/projects`) return Promise.resolve(Response.json({ items: [{ ...projectFixture, registry_hold: isProjectHeld ? HELD : null }] }));
    return Promise.resolve(Response.json({ code: "not_found", message: "No answer in this test" }, { status: 404 }));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const view = (children: ReactNode) => render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>);
  return { paths, view };
}

afterEach(() => { cleanup(); navigation.pathname = "/"; navigation.search = ""; });

describe("SettingsTabs", () => {
  it("marks the current tab and carries the environment, not the tab's own query", async () => {
    navigation.pathname = `${BASE}/settings/properties`;
    navigation.search = "env=staging&deletion=pdl_01j3tw4000e008000000000a01";
    const { container } = render(<SettingsTabs organizationId={ORG} projectId={PROJECT} />);
    const tab = (name: string) => screen.getByRole("link", { name });
    expect(tab("Ключи свойств").getAttribute("aria-current")).toBe("page");
    expect(tab("Основные").getAttribute("aria-current")).toBeNull();
    expect(tab("Основные").getAttribute("href")).toBe(`${BASE}/settings?env=staging`);
    expect(tab("Экспорт").getAttribute("href")).toBe(`${BASE}/settings/exports?env=staging`);
    expect(container.innerHTML).not.toContain("deletion");
    await expectNoAxeViolations(container);
  });
});

describe("ProjectServiceFrame", () => {
  const body = vi.fn(({ scope }: { readonly scope: { readonly environment: string } }) => <p>Тело экрана: {scope.environment}</p>);

  it("gives the screen the environment of the address and shows the project's name and the tabs", async () => {
    navigation.pathname = `${BASE}/settings/exports`;
    navigation.search = "env=staging";
    const { view } = setup();
    view(<ProjectServiceFrame organizationId={ORG} projectId={PROJECT} title="Экспорт" hasTabs>{body}</ProjectServiceFrame>);
    expect(await screen.findByText("Тело экрана: staging")).toBeTruthy();
    expect(screen.getByRole("heading", { level: 1, name: "Экспорт" })).toBeTruthy();
    expect(screen.getByText(projectFixture.name)).toBeTruthy();
    expect(screen.getByRole("navigation", { name: "Разделы настроек проекта" })).toBeTruthy();
  });

  it.each([
    ["project", { isProjectHeld: true }, HOLD_TEXT.project],
    ["organization", { isOrganizationHeld: true }, HOLD_TEXT.organization],
  ] as const)("a %s on registry hold: the hold screen, no data and no word about deletion", async (_entity, held, text) => {
    navigation.pathname = `${BASE}/realtime`;
    const { view } = setup(held);
    body.mockClear();
    const { container } = view(<ProjectServiceFrame organizationId={ORG} projectId={PROJECT} title="Недавняя активность">{body}</ProjectServiceFrame>);
    expect(await screen.findByText(`${text}.`)).toBeTruthy();
    await waitFor(() => { expect(container.textContent).not.toContain(projectFixture.name); });
    expect(body).not.toHaveBeenCalled();
    expect(container.textContent).not.toMatch(/удал/i);
    await expectNoAxeViolations(container);
  });
});

describe("the owner's way to the audit journal", () => {
  it("only the owner gets the link in the organization's settings", async () => {
    const owner = setup();
    owner.view(<OrganizationSettings organizationId={ORG} />);
    expect((await screen.findByRole("link", { name: "Открыть журнал аудита" })).getAttribute("href")).toBe(`/o/${ORG}/settings/audit`);
    cleanup();
    for (const role of ["admin", "viewer"]) {
      setup({ role }).view(<OrganizationSettings organizationId={ORG} />);
      expect(await screen.findByLabelText("Название организации")).toBeTruthy();
      expect(screen.queryByRole("link", { name: "Открыть журнал аудита" }), role).toBeNull();
      cleanup();
    }
  });

  it("an organization on registry hold: the audit page shows the hold screen and reads no journal", async () => {
    const { paths, view } = setup({ isOrganizationHeld: true });
    view(<AuditScreen organizationId={ORG} />);
    expect(await screen.findByText(`${HOLD_TEXT.organization}.`)).toBeTruthy();
    expect(paths).not.toContain(`/v1/orgs/${ORG}/audit`);
  });
});
