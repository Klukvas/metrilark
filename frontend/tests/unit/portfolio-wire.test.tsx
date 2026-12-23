// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { usePortfolioReport } from "@/lib/reports/use-portfolio";
import { ServicesContext, type AppServices } from "@/lib/services";
import { DEFAULT_REPORT_STATE } from "@/lib/url/report-state";
import { portfolio } from "../../fixtures/dto/portfolio";

afterEach(() => { cleanup(); });
it("normal portfolio GET serializes only contract query parameters for a custom range", async () => {
  const requests: URL[] = [];
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient((request) => {
    requests.push(new URL(request.url));
    return Promise.resolve(new Response(JSON.stringify(portfolio.cases[0]?.response), { status: 200, headers: { "Content-Type": "application/json" } }));
  }, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  const range = { kind: "custom", from: "2026-11-01", to: "2026-11-07" } as const;
  const query = renderHook(() => usePortfolioReport("org_01j3tw4000e00800000000005h", { ...DEFAULT_REPORT_STATE, period: range }), { wrapper });
  await waitFor(() => expect(query.result.current.isSuccess).toBe(true));
  expect(requests).toHaveLength(1);
  expect(Object.fromEntries(requests[0]?.searchParams ?? [])).toEqual({ environment: "production", from: range.from, to: range.to, compare: "none" });
});
