// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import type * as Queries from "@/lib/queries";
import { OverviewScreen } from "@/app/o/[org]/p/[project]/overview/overview-screen";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import { breakdownReference } from "../../fixtures/dto/breakdown-reference";
import { dimensionList } from "../../fixtures/dto/dimensions";
import { overviewReference } from "../../fixtures/dto/overview-reference";
import { timeseriesZeroBaseline } from "../../fixtures/dto/timeseries-reference";

const context = vi.hoisted(() => ({ filters: [] as readonly string[] }));
vi.mock("@/components/shell/context-bar", () => ({ ContextBar: () => null }));
vi.mock("@/lib/url/use-report-state", () => ({ useReportState: () => ({ state: { environment: "production", period: { kind: "custom", from: "2026-11-01", to: "2026-11-07" }, compare: "previous_period", filters: context.filters, metric: "pageviews", interval: "day", goal: null }, update: vi.fn() }) }));
vi.mock("@/lib/queries", async () => {
  const actual = await vi.importActual<typeof Queries>("@/lib/queries");
  const { mockProjectsByOrg, MOCK_ORG_ID } = await import("../../fixtures/dto/session");
  return { ...actual, useProjects: () => ({ data: mockProjectsByOrg[MOCK_ORG_ID], isSuccess: true }) };
});
afterEach(() => { cleanup(); context.filters = []; });

const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200, headers: { "Content-Type": "application/json" } });

/** Every block but the series answers at once; the series waits for the test. */
function transport(pending: ((response: Response) => void)[]) {
  return (request: Request): Promise<Response> => {
    const path = new URL(request.url).pathname;
    if (path.endsWith("/reports/timeseries")) return new Promise((resolve) => pending.push(resolve));
    if (path.endsWith("/reports/overview")) return Promise.resolve(json(overviewReference));
    if (path.endsWith("/dimensions")) return Promise.resolve(json(dimensionList));
    return Promise.resolve(json(breakdownReference));
  };
}

it("the overview keeps old values visibly marked busy while a filtered series is pending", async () => {
  const pending: ((response: Response) => void)[] = [];
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(transport(pending), "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  const props = { organizationId: "org_01j3tw4000e00800000000005h", projectId: "prj_01j3tw4000e008000000000051" };
  const view = render(<OverviewScreen {...props} />, { wrapper });
  const reply = async (index: number, value: number) => {
    await waitFor(() => expect(pending[index]).toBeTypeOf("function"));
    const series = timeseriesZeroBaseline.data.timeseries;
    if (!series) throw new Error("Missing fixture");
    const body = { ...timeseriesZeroBaseline, data: { ...timeseriesZeroBaseline.data, timeseries: { ...series, points: series.points.map((point, index) => index === 0 ? { ...point, value } : point) } } };
    await act(async () => { pending[index]?.(json(body)); await new Promise((resolve) => setTimeout(resolve, 20)); });
  };
  await reply(0, 412);
  const region = screen.getByRole("region", { name: "Динамика" });
  // The answer settles through several client ticks; under load a fixed wait was not enough.
  expect((await within(region).findByRole("cell", { name: "412" })).textContent).toBe("412");
  context.filters = ["path:is:/pricing"];
  view.rerender(<OverviewScreen {...props} />);
  expect(within(region).getByRole("cell", { name: "412" }).textContent).toBe("412");
  expect(within(region).getByRole("status", { name: "Обновляется" }).textContent).toBe("Обновляется");
  expect(region.getAttribute("aria-busy")).toBe("true");
  await reply(1, 999);
  expect((await within(region).findByRole("cell", { name: "999" })).textContent).toBe("999");
  expect(within(region).queryByRole("status", { name: "Обновляется" })).toBeNull();
  expect(region.getAttribute("aria-busy")).toBe("false");
});
