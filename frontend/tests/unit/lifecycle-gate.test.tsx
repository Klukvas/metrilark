// @vitest-environment jsdom
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { HOLD_TEXT, LifecycleGate, lifecycleScreenOf, useReportDeleting } from "@/components/reports/lifecycle-gate";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient, unwrap } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectScope } from "@/lib/query/keys";
import { classifyReportFailure } from "@/lib/reports/report-failure";
import { ServicesContext, useServices, type AppServices } from "@/lib/services";

import { utcDateTime } from "@/lib/billing/billing-format";

import { DELETION_NOW, deletionCases } from "../../fixtures/dto/deletion";
import { errors } from "../../fixtures/dto/errors";
import {
  LIFECYCLE_ORG_ID, LIFECYCLE_PROJECT_ID, organizationDeleting, organizationOnHold, projectDeleting, projectListWith, projectOnHold, sessionWith,
} from "../../fixtures/dto/lifecycle";
import { overview } from "../../fixtures/dto/overview";
import { mockProjectsByOrg, mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

afterEach(() => { cleanup(); vi.useRealTimers(); });

const BASE_URL = "https://app.test/api";
const SCOPE: ProjectScope = { organizationId: LIFECYCLE_ORG_ID, projectId: LIFECYCLE_PROJECT_ID, environment: "production" };
const OTHER_PROJECT_ID = "prj_01j3tw4000e008000000000052";
const DELETION_WORDS = /удал/i;
const report = overview.cases[0]?.response;
if (!report) throw new Error("Missing overview fixture");

type Json = Readonly<Record<string, unknown>>;
interface Routes {
  readonly report: { readonly status: number; readonly body: Json };
  readonly projects: () => { readonly status: number; readonly body: Json };
  readonly session: () => Json;
}

const json = (status: number, body: Json) => new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });

function errorCase(id: string) {
  const found = errors.cases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing error case ${id}`);
  return { status: found.status, body: found.response };
}

function setup(routes: Routes) {
  const calls: string[] = [];
  const fetchImpl = (request: Request) => {
    const path = new URL(request.url).pathname.replace("/api", "");
    calls.push(path);
    if (path.endsWith("/reports/overview")) return Promise.resolve(json(routes.report.status, routes.report.body));
    if (path.endsWith("/projects")) {
      const answer = routes.projects();
      return Promise.resolve(json(answer.status, answer.body));
    }
    if (path === "/session") return Promise.resolve(json(200, routes.session()));
    if (path === "/v1/orgs") return Promise.resolve(json(200, { items: mockSession.organizations }));
    if (path === `/v1/orgs/${LIFECYCLE_ORG_ID}/deletion`) return Promise.resolve(json(200, deletionCases.organizationScheduled));
    if (path.endsWith(`/projects/${LIFECYCLE_PROJECT_ID}/deletion`)) return Promise.resolve(json(200, deletionCases.projectScheduled));
    return Promise.resolve(json(404, { code: "not_found", message: "Нет такого пути." }));
  };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, BASE_URL), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  // Cached answers from before the 409: data of the entity and a project list that predates the hold.
  queryClient.setQueryData(queryKeys.report({ ...SCOPE, environment: "staging" }, "overview", {}), report);
  queryClient.setQueryData(queryKeys.report({ ...SCOPE, projectId: OTHER_PROJECT_ID }, "overview", {}), report);
  queryClient.setQueryData(queryKeys.projects(LIFECYCLE_ORG_ID), mockProjectsByOrg[LIFECYCLE_ORG_ID]);
  const wrap = (children: ReactNode) => <ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>;
  return { calls, queryClient, wrap };
}

/** A report block as S8 will wire it: classify the failure and tell the gate about a 409. */
function OverviewBlock() {
  const { api } = useServices();
  const query = useQuery({
    queryKey: queryKeys.report(SCOPE, "overview", {}),
    queryFn: async ({ signal }) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/overview", {
      params: { path: { org_id: SCOPE.organizationId, project_id: SCOPE.projectId }, query: { environment: SCOPE.environment, from: "2026-11-01", to: "2026-11-07" } }, signal,
    })),
  });
  const failure = query.isError ? classifyReportFailure(query.error, { receivedAt: query.errorUpdatedAt, isOnline: true }) : null;
  useReportDeleting(failure);
  return <p>{query.data ? `Отчёт ${query.data.scope.project_id}` : "Загрузка"}</p>;
}

function renderGate(routes: Routes) {
  const harness = setup(routes);
  const view = render(harness.wrap(<main><LifecycleGate organizationId={LIFECYCLE_ORG_ID} projectId={LIFECYCLE_PROJECT_ID}><OverviewBlock /></LifecycleGate></main>));
  return { ...harness, view };
}

const keysOf = (client: QueryClient) => client.getQueryCache().getAll().map((query) => JSON.stringify(query.queryKey));
const reportCalls = (calls: readonly string[]) => calls.filter((path) => path.endsWith("/reports/overview")).length;
const projectList = (project: typeof projectOnHold) => () => ({ status: 200, body: projectListWith(project) });

describe("LifecycleGate: 409 of the entity picks hold or deletion by registry_hold", () => {
  it("a held project gets the hold screen from lifecycle.md, without a word about deletion or its data", async () => {
    const { calls, queryClient, view } = renderGate({ report: errorCase("err-project-deleting"), projects: projectList(projectOnHold), session: () => mockSession });
    expect((await screen.findByText(`${HOLD_TEXT.project}.`)).getAttribute("role")).toBe("status");
    expect(view.container.textContent).not.toMatch(DELETION_WORDS);
    expect(view.container.textContent).not.toContain(projectOnHold.name);
    // The cached list said `registry_hold: null`; only the list fetched after the 409 decides.
    expect(calls.filter((path) => path.endsWith("/projects"))).toHaveLength(1);
    await expectNoAxeViolations(view.container);
    expect(keysOf(queryClient).some((key) => key.includes(LIFECYCLE_PROJECT_ID))).toBe(false);
    expect(keysOf(queryClient).some((key) => key.includes(OTHER_PROJECT_ID))).toBe(true);
  });

  it("a project being deleted gets the deletion panel: the cancel date, the cancel and a link to its settings", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: Date.parse(DELETION_NOW) });
    const { queryClient } = renderGate({ report: errorCase("err-project-deleting"), projects: projectList(projectDeleting), session: () => mockSession });
    expect((await screen.findByRole("heading", { name: "Проект удаляется" })).textContent).toBe("Проект удаляется");
    expect(screen.getByRole("link", { name: "Настройки проекта" }).getAttribute("href")).toBe(`/o/${LIFECYCLE_ORG_ID}/p/${LIFECYCLE_PROJECT_ID}/settings`);
    expect(await screen.findByText(plain(`Отмена доступна до ${utcDateTime(deletionCases.projectScheduled.purge_after)}.`))).toBeTruthy();
    expect(await screen.findByRole("button", { name: "Отменить удаление" })).toBeTruthy();
    expect(screen.queryByText(/^Отчёт /)).toBeNull();
    // Only the deletion resource, read after the drop, is cached for the project: none of its data.
    expect(keysOf(queryClient).filter((key) => key.includes(LIFECYCLE_PROJECT_ID))).toEqual([JSON.stringify(queryKeys.projectDeletion(LIFECYCLE_ORG_ID, LIFECYCLE_PROJECT_ID))]);
  });

  it("an organization on hold: the session is re-read and every cached answer of the organization is dropped", async () => {
    const { queryClient, view } = renderGate({ report: errorCase("err-organization-deleting"), projects: projectList(projectOnHold), session: () => sessionWith(organizationOnHold) });
    expect((await screen.findByText(`${HOLD_TEXT.organization}.`)).getAttribute("role")).toBe("status");
    expect(view.container.textContent).not.toMatch(DELETION_WORDS);
    expect(keysOf(queryClient).filter((key) => key.startsWith(`["org","${LIFECYCLE_ORG_ID}"`))).toEqual([]);
  });

  it("an organization being deleted gets its deletion screen that leads to the choice of organization, not to its own pages", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: Date.parse(DELETION_NOW) });
    renderGate({ report: errorCase("err-organization-deleting"), projects: projectList(projectOnHold), session: () => sessionWith(organizationDeleting) });
    expect((await screen.findByRole("heading", { name: "Организация удаляется" })).textContent).toBe("Организация удаляется");
    // Its settings answer the same 409: the link must not lead back into the organization.
    expect(screen.getByRole("link", { name: "К выбору организации" }).getAttribute("href")).toBe("/");
    expect(screen.queryByRole("link", { name: "Настройки организации" })).toBeNull();
    expect(await screen.findByText(plain(`Отмена доступна до ${utcDateTime(deletionCases.organizationScheduled.purge_after)}.`))).toBeTruthy();
    expect(await screen.findByRole("button", { name: "Отменить удаление" })).toBeTruthy();
  });

  it("the gate stays closed: the failed report is not requested again", async () => {
    const { calls } = renderGate({ report: errorCase("err-project-deleting"), projects: projectList(projectDeleting), session: () => mockSession });
    await screen.findByRole("heading", { name: "Проект удаляется" });
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(reportCalls(calls)).toBe(1);
  });

  it("a failed re-read never guesses: a neutral error and «Повторить» that reads again", async () => {
    let answers = 0;
    const projects = () => (answers++ === 0 ? { status: 503, body: { code: "temporarily_unavailable", message: "Временно недоступно." } } : { status: 200, body: projectListWith(projectOnHold) });
    const { view } = renderGate({ report: errorCase("err-project-deleting"), projects, session: () => mockSession });
    expect((await screen.findByRole("alert")).textContent).toBe("Проект сейчас недоступен");
    expect(view.container.textContent).not.toMatch(DELETION_WORDS);
    fireEvent.click(screen.getByRole("button", { name: "Повторить" }));
    expect((await screen.findByText(`${HOLD_TEXT.project}.`)).getAttribute("role")).toBe("status");
  });

  it("a report that loads keeps the gate open", async () => {
    renderGate({ report: { status: 200, body: report }, projects: projectList(projectOnHold), session: () => mockSession });
    expect((await screen.findByText(`Отчёт ${report.scope.project_id}`)).textContent).toBe(`Отчёт ${report.scope.project_id}`);
  });

  it("lifecycleScreenOf: only a present registry_hold means hold", () => {
    expect(lifecycleScreenOf(projectOnHold)).toBe("hold");
    expect(lifecycleScreenOf(projectDeleting)).toBe("deleting");
    expect(lifecycleScreenOf(undefined)).toBe("deleting");
  });

  it("the hold texts say nothing about deletion", () => {
    expect(HOLD_TEXT.project).not.toMatch(DELETION_WORDS);
    expect(HOLD_TEXT.organization).not.toMatch(DELETION_WORDS);
  });
});
