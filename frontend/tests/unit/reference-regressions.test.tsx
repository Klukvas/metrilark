import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";

import { PortfolioScreen } from "@/app/o/[org]/projects/portfolio-screen";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

vi.mock("@/lib/url/use-report-state", () => ({
  useReportState: () => ({ state: { environment: "production", period: { kind: "preset", preset: "today" }, compare: "previous_period", filters: [] }, update: vi.fn() }),
}));

/**
 * The server has no browser calendar (4-02 S3/S4): the portfolio's first
 * render — the server's and the hydrating one — names no dates and asks the
 * API nothing, so a preset is never counted in the server's timezone.
 */
it("the server render of the portfolio waits for the browser's calendar and asks nothing", () => {
  const fetchImpl = vi.fn(() => Promise.reject(new Error("The server render must not ask the API")));
  const queryClient = new QueryClient();
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const html = renderToStaticMarkup(<ServicesContext value={services}><QueryClientProvider client={queryClient}><PortfolioScreen organizationId="org_01j3tw4000e00800000000005h" /></QueryClientProvider></ServicesContext>);
  expect(html).toContain("Период загружается");
  expect(html).toContain("Загрузка проектов");
  expect(html).not.toMatch(/\d{4}-\d{2}-\d{2}/);
  expect(fetchImpl).not.toHaveBeenCalled();
});
