import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, expect, it, vi } from "vitest";
import { createApiClient, unwrap } from "@/lib/api/client";
import { createMockFetch } from "@/mocks/transport";
import { KpiGrid } from "@/components/reports/kpi-grid";
import { MetricChart } from "@/components/reports/metric-chart";

afterEach(() => vi.unstubAllGlobals());
it.each(["standard", "zero"])("the integrated %s overview uses one current total and one previous baseline", async (scenario) => {
  vi.stubGlobal("document", { cookie: `mlk_reference=${scenario}` });
  const api = createApiClient(createMockFetch(), "http://localhost/api");
  const path = { org_id: "org_01j3tw4000e00800000000005h", project_id: "prj_01j3tw4000e008000000000051" };
  const query = { environment: "production", from: "2026-11-01", to: "2026-11-07", compare: "previous_period" } as const;
  const overview = unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/overview", { params: { path, query } }));
  const series = unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/timeseries", { params: { path, query: { ...query, metric: "pageviews", interval: "day" } } }));
  const breakdown = unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/breakdown/{dimension}", { params: { path: { ...path, dimension: "path" }, query } }));
  const html = renderToStaticMarkup(<><KpiGrid report={overview} selected="pageviews" onSelect={() => undefined} goal={null} /><MetricChart report={series} interval="day" isHourAvailable onIntervalChange={() => undefined} /></>);
  const metric = overview.data.metrics?.find((item) => item.key === "pageviews");
  // A previous period without anything to compare with is one note, not a dashed line and a column of zeros.
  expect(html).toContain((metric?.previous ?? 0) > 0 ? "Прошлый период" : "В прошлом периоде нет данных для сравнения");
  const points = series.data.timeseries?.points ?? [];
  expect(points.reduce((sum, point) => sum + (point.previous ?? 0), 0)).toBe(metric?.previous);
  expect(points.reduce((sum, point) => sum + (point.value ?? 0), 0)).toBe(metric?.value);
  const rows = [...(breakdown.data.breakdown?.rows ?? []), ...(breakdown.data.breakdown?.other ? [breakdown.data.breakdown.other] : [])];
  expect(rows.reduce((sum, row) => sum + (row.metrics.find((item) => item.key === "pageviews")?.value ?? 0), 0)).toBe(metric?.value);
});

it("the gaps scenario keeps all three report blocks on one available period and total", async () => {
  vi.stubGlobal("document", { cookie: "mlk_reference=gaps" });
  const api = createApiClient(createMockFetch(), "http://localhost/api");
  const path = { org_id: "org_01j3tw4000e00800000000005h", project_id: "prj_01j3tw4000e008000000000051" };
  const query = { environment: "production", from: "2026-11-01", to: "2026-11-07", compare: "previous_period" } as const;
  const overview = unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/overview", { params: { path, query } }));
  const series = unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/timeseries", { params: { path, query: { ...query, metric: "pageviews", interval: "day" } } }));
  const breakdown = unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/breakdown/{dimension}", { params: { path: { ...path, dimension: "path" }, query } }));
  for (const block of [series, breakdown]) {
    expect(block.period).toEqual(overview.period);
    expect(block.scope).toEqual(overview.scope);
    expect(block.data_gaps).toEqual(overview.data_gaps);
  }
  const current = overview.data.metrics?.find((metric) => metric.key === "pageviews")?.value;
  expect(series.data.timeseries?.points.some((point) => point.value === null && point.reason === "data_unavailable")).toBe(true);
  expect(series.data.timeseries?.points.reduce((sum, point) => sum + (point.value ?? 0), 0)).toBe(current);
  const rows = [...(breakdown.data.breakdown?.rows ?? []), ...(breakdown.data.breakdown?.other ? [breakdown.data.breakdown.other] : [])];
  expect(rows.reduce((sum, row) => sum + (row.metrics.find((metric) => metric.key === "pageviews")?.value ?? 0), 0)).toBe(current);
});
