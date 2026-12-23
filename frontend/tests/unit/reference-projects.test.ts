import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ReportMeta } from "@/components/reports/report-meta";
import { afterEach, expect, it, vi } from "vitest";
import { createApiClient, unwrap } from "@/lib/api/client";
import { createMockFetch } from "@/mocks/transport";
import { mockPortfolio } from "./support/mock-portfolio";
import { alternateReports } from "../../fixtures/dto/alternate-reports";
import { mockProjectsByOrg, MOCK_ORG_ID } from "../../fixtures/dto/session";

afterEach(() => vi.unstubAllGlobals());
it.each([
  ["standard", "prj_01j3tw4000e008000000000052"],
  ["zero", "prj_01j3tw4000e008000000000055"],
  ["zero", "prj_01j3tw4000e008000000000056"],
])("%s project %s keeps its identity and timezone across catalog and report blocks", async (scenario, projectId) => {
  vi.stubGlobal("document", { cookie: `mlk_reference=${scenario}` });
  const row = (await mockPortfolio({ from: "2026-11-01", to: "2026-11-07" })).projects.find((project) => project.project_id === projectId);
  const known = mockProjectsByOrg[MOCK_ORG_ID]?.items.find((project) => project.id === projectId);
  expect(row?.project_id).toBe(projectId);
  expect(known?.name).toBe(row?.name);
  expect(known?.timezone).toBe(row?.timezone);
  expect(alternateReports.get(projectId)?.context.project_timezone).toBe(known?.timezone);
  const api = createApiClient(createMockFetch(), "https://app.test/api");
  const path = { org_id: MOCK_ORG_ID, project_id: projectId };
  const query = { environment: "production", from: "2026-11-01", to: "2026-11-07" } as const;
  const overview = unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/overview", { params: { path, query } }));
  const series = unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/timeseries", { params: { path, query: { ...query, metric: "pageviews", interval: "day" } } }));
  const breakdown = unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/breakdown/{dimension}", { params: { path: { ...path, dimension: "path" }, query } }));
  for (const block of [overview, series, breakdown]) {
    expect(block.scope.project_id).toBe(projectId);
    expect(block.period.timezone).toBe(known?.timezone);
  }
  expect(overview.data.metrics).toEqual(row?.metrics);
  if (scenario === "standard") {
    expect(overview.data.metrics?.find((metric) => metric.key === "pageviews")?.value).toBe(40210);
    expect(series.errors?.[0]?.block).toBe("timeseries");
    expect(breakdown.errors?.[0]?.block).toBe("breakdown");
  } else if (projectId === "prj_01j3tw4000e008000000000055") {
    expect(overview.data.metrics?.find((metric) => metric.key === "visitors")?.value).toBe(37);
    expect(overview.data.metrics?.find((metric) => metric.key === "pageviews")?.value).toBe(58);
    expect(series.errors?.[0]?.block).toBe("timeseries");
    expect(breakdown.errors?.[0]?.block).toBe("breakdown");
  } else {
    expect(overview.data.metrics?.find((metric) => metric.key === "pageviews")?.value).toBe(0);
    expect(series.data.timeseries?.points).toEqual([]);
    expect(breakdown.data.breakdown?.rows).toEqual([]);
  }
});


it("project 054 preserves its known current-period gap and shows the available-part warning", async () => {
  vi.stubGlobal("document", { cookie: "mlk_reference=standard" });
  const projectId = "prj_01j3tw4000e008000000000054";
  const row = (await mockPortfolio({ from: "2026-11-01", to: "2026-11-07" })).projects.find((project) => project.project_id === projectId);
  const api = createApiClient(createMockFetch(), "https://app.test/api");
  const report = unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/overview", { params: { path: { org_id: MOCK_ORG_ID, project_id: projectId }, query: { environment: "production", from: "2026-11-01", to: "2026-11-07" } } }));
  expect(row?.data_gaps).toHaveLength(1);
  expect(report.data_gaps).toEqual(row?.data_gaps);
  expect(renderToStaticMarkup(createElement(ReportMeta, { report }))).toContain("Значения посчитаны по доступной части периода.");
});
