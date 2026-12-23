// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { PortfolioScreen } from "@/app/o/[org]/projects/portfolio-screen";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import { DEFAULT_REPORT_STATE, type ReportState } from "@/lib/url/report-state";

import { tokyoAndLosAngeles } from "../../fixtures/dto/portfolio-timezones";

/**
 * The card's two component tests for portfolio presets across timezones
 * (4-02 S3, on the screen since S4): a browser in Europe/Kyiv at
 * 2026-11-11T23:30:00Z renders `PortfolioScreen` over a stubbed API.
 */


const urlState = vi.hoisted(() => ({ current: null as ReportState | null }));
vi.mock("@/lib/url/use-report-state", () => ({
  useReportState: () => {
    if (urlState.current === null) throw new Error("The test sets the URL state first");
    return { state: urlState.current, update: vi.fn() };
  },
}));

const ORGANIZATION_ID = "org_01j3tw4000e00800000000005h";
// 23:59:50 on 11 November in Kyiv.
const BEFORE_MIDNIGHT = Date.parse("2026-11-11T21:59:50Z");

afterEach(() => { cleanup(); vi.useRealTimers(); vi.unstubAllEnvs(); });

describe("the portfolio at the browser's midnight", () => {
  it("«Сегодня» takes the new day in one step: one request, the header and the dates agree, the table stays", async () => {
    vi.stubEnv("TZ", "Europe/Kyiv");
    vi.useFakeTimers({ now: BEFORE_MIDNIGHT, toFake: ["Date"] });
    const requests: URL[] = [];
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    let release: () => void = () => undefined;
    const services: AppServices = {
      api: createApiClient((request) => {
        const url = new URL(request.url);
        requests.push(url);
        const respond = () => new Response(JSON.stringify(tokyoAndLosAngeles), { status: 200, headers: { "Content-Type": "application/json" } });
        if (requests.length === 1) return Promise.resolve(respond());
        return new Promise<Response>((resolve) => { release = () => resolve(respond()); });
      }, "https://app.test/api"),
      queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn(),
    };
    const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
    urlState.current = { ...DEFAULT_REPORT_STATE, period: { kind: "preset", preset: "today" } };
    render(<PortfolioScreen organizationId={ORGANIZATION_ID} />, { wrapper });
    await screen.findByRole("rowheader", { name: /^Токио: магазин/ });
    expect(screen.getByText(/^Период: 11 нояб\. 2026/)).toBeTruthy();

    vi.setSystemTime(Date.parse("2026-11-11T22:00:10Z"));
    act(() => { window.dispatchEvent(new Event("focus")); });

    expect(screen.getByText(/^Период: 12 нояб\. 2026/)).toBeTruthy();
    expect(requests.map((url) => [url.searchParams.get("from"), url.searchParams.get("to")])).toEqual([
      ["2026-11-11", "2026-11-11"],
      ["2026-11-12", "2026-11-12"],
    ]);
    // The table of the previous day stays while the new one is on its way.
    expect(within(screen.getByRole("table")).getByRole("rowheader", { name: /^Токио: магазин/ })).toBeTruthy();
    await act(async () => { release(); await Promise.resolve(); });
  });
});
