// @vitest-environment jsdom
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { cleanup, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { HOLD_TEXT, LifecycleGate } from "@/components/reports/lifecycle-gate";
import { ReportBlock } from "@/components/reports/report-block";
import { createApiClient, unwrap } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectScope } from "@/lib/query/keys";
import { isStale, staleMarkerText } from "@/lib/reports/freshness";
import type { Report } from "@/lib/reports/types";
import { ServicesContext, useServices, type AppServices } from "@/lib/services";

import { errors } from "../../fixtures/dto/errors";
import {
  LIFECYCLE_ORG_ID, LIFECYCLE_PROJECT_ID, organizationDeleting, projectDeleting, projectListWith, projectOnHold, sessionWith,
} from "../../fixtures/dto/lifecycle";
import { overview } from "../../fixtures/dto/overview";
import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

/**
 * S8 wiring of S4 into `ReportBlock`: a 409 of the project or organization in
 * any block closes the surrounding `LifecycleGate`, and a successful report
 * generated over 120 s after its watermark carries «Данные устарели».
 */

afterEach(cleanup);

const BASE_URL = "https://app.test/api";
const SCOPE: ProjectScope = { organizationId: LIFECYCLE_ORG_ID, projectId: LIFECYCLE_PROJECT_ID, environment: "production" };
const LOADING = { kind: "metrics", label: "Загрузка показателей" } as const;
const fresh = overview.cases[0]?.response;
if (!fresh) throw new Error("Missing overview fixture");
const stale: Report = { ...fresh, generated_at: new Date(Date.parse(fresh.freshness.processed_until) + 10 * 60_000).toISOString() };

type Json = Readonly<Record<string, unknown>>;
interface Answers {
  readonly report: { readonly status: number; readonly body: Json };
  readonly projects?: Json;
  readonly session?: Json;
}

const json = (status: number, body: Json) => new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });

function errorCase(id: string) {
  const found = errors.cases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing error case ${id}`);
  return { status: found.status, body: found.response };
}

function servicesFor(answers: Answers): { readonly services: AppServices; readonly reportCalls: () => number } {
  let reports = 0;
  const fetchImpl = (request: Request) => {
    const path = new URL(request.url).pathname.replace("/api", "");
    if (path.endsWith("/reports/overview")) { reports += 1; return Promise.resolve(json(answers.report.status, answers.report.body)); }
    if (path.endsWith("/projects")) return Promise.resolve(json(200, answers.projects ?? projectListWith(projectOnHold)));
    if (path === "/session") return Promise.resolve(json(200, answers.session ?? mockSession));
    return Promise.resolve(json(404, { code: "not_found", message: "Нет такого пути." }));
  };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return { services: { api: createApiClient(fetchImpl, BASE_URL), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() }, reportCalls: () => reports };
}

/** A block as the screens mount it: nothing but `ReportBlock` over a report query. */
function OverviewBlock() {
  const { api } = useServices();
  const query = useQuery({
    queryKey: queryKeys.report(SCOPE, "overview", {}),
    queryFn: async ({ signal }) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/overview", {
      params: { path: { org_id: SCOPE.organizationId, project_id: SCOPE.projectId }, query: { environment: SCOPE.environment, from: "2026-11-01", to: "2026-11-07" } }, signal,
    })),
  });
  return <section aria-label="Показатели"><ReportBlock query={query} loading={LOADING} render={(report) => <p>Отчёт {report.scope.project_id}</p>} /></section>;
}

function renderBlock(answers: Answers, { isGated = true }: { readonly isGated?: boolean } = {}) {
  const { services, reportCalls } = servicesFor(answers);
  const block = isGated ? <LifecycleGate organizationId={LIFECYCLE_ORG_ID} projectId={LIFECYCLE_PROJECT_ID}><OverviewBlock /></LifecycleGate> : <OverviewBlock />;
  const tree: ReactNode = <ServicesContext value={services}><QueryClientProvider client={services.queryClient}><main>{block}</main></QueryClientProvider></ServicesContext>;
  return { view: render(tree), reportCalls };
}

describe("ReportBlock inside LifecycleGate: a 409 of the entity closes the screen", () => {
  it("a project being deleted: the block's 409 opens the deletion screen and its data is gone", async () => {
    const { view, reportCalls } = renderBlock({ report: errorCase("err-project-deleting"), projects: projectListWith(projectDeleting) });
    expect((await screen.findByRole("heading", { name: "Проект удаляется" })).textContent).toBe("Проект удаляется");
    expect(screen.queryByRole("region", { name: "Показатели" })).toBeNull();
    expect(screen.queryByText("Отчёт сейчас недоступен")).toBeNull();
    expect(reportCalls()).toBe(1);
    await expectNoAxeViolations(view.container);
  });

  it("a project on hold: the same 409 opens the hold screen, without a word about deletion", async () => {
    const { view } = renderBlock({ report: errorCase("err-project-deleting"), projects: projectListWith(projectOnHold) });
    expect((await screen.findByText(`${HOLD_TEXT.project}.`)).getAttribute("role")).toBe("status");
    expect(view.container.textContent).not.toMatch(/удал/i);
  });

  it("an organization being deleted: its screen leads to the choice of organization", async () => {
    renderBlock({ report: errorCase("err-organization-deleting"), session: sessionWith(organizationDeleting) });
    await screen.findByRole("heading", { name: "Организация удаляется" });
    expect(screen.getByRole("link", { name: "К выбору организации" }).getAttribute("href")).toBe("/");
  });

  it("outside a gate the block itself stays neutral: «Отчёт сейчас недоступен», no word about deletion", async () => {
    const { view } = renderBlock({ report: errorCase("err-project-deleting") }, { isGated: false });
    expect((await screen.findByText("Отчёт сейчас недоступен")).getAttribute("role")).toBe("status");
    expect(view.container.textContent).not.toMatch(/удал/i);
  });
});

describe("ReportBlock: «Устарело» by isStale", () => {
  it("a report generated over 120 s after its watermark carries the marker next to its data", async () => {
    expect(isStale(stale)).toBe(true);
    const { view } = renderBlock({ report: { status: 200, body: stale } });
    expect(await screen.findByText(`Отчёт ${stale.scope.project_id}`)).toBeTruthy();
    expect(screen.getByText(plain(staleMarkerText(stale) ?? "missing marker"))).toBeTruthy();
    await expectNoAxeViolations(view.container);
  });

  it("a fresh report has no marker", async () => {
    expect(isStale(fresh)).toBe(false);
    renderBlock({ report: { status: 200, body: fresh } });
    expect(await screen.findByText(`Отчёт ${fresh.scope.project_id}`)).toBeTruthy();
    expect(screen.queryByText(/Данные устарели/)).toBeNull();
  });
});
