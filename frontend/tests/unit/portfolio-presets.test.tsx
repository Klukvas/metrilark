// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { PortfolioScreen } from "@/app/o/[org]/projects/portfolio-screen";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { PORTFOLIO_INCOMPLETE_TEXT } from "@/lib/reports/portfolio";
import { ServicesContext, type AppServices } from "@/lib/services";
import { DEFAULT_REPORT_STATE, type Period, type ReportState } from "@/lib/url/report-state";

import { errors } from "../../fixtures/dto/errors";
import { PRESET_NOW, losAngelesPreviousDay, tokyoAndLosAngeles } from "../../fixtures/dto/portfolio-timezones";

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
// ICU may still name Kyiv by its old spelling; both are the same zone.
const KYIV = expect.stringMatching(/^Europe\/Ki(?:y|e)v$/) as unknown;
const TODAY: Period = { kind: "preset", preset: "today" };

type Answer = { readonly status: number; readonly body: unknown };
type Route = (from: string | null, to: string | null) => Answer;

const periodInFuture = errors.cases.find((item) => item.id === "err-portfolio-period-in-future");
if (periodInFuture === undefined) throw new Error("err-portfolio-period-in-future is missing from errors.json");
const refused: Answer = { status: periodInFuture.status, body: periodInFuture.response };

function renderPortfolio(period: Period, route: Route) {
  const requests: URL[] = [];
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = {
    api: createApiClient((request) => {
      const url = new URL(request.url);
      requests.push(url);
      const answer = route(url.searchParams.get("from"), url.searchParams.get("to"));
      return Promise.resolve(new Response(JSON.stringify(answer.body), { status: answer.status, headers: { "Content-Type": "application/json" } }));
    }, "https://app.test/api"),
    queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn(),
  };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  urlState.current = { ...DEFAULT_REPORT_STATE, period };
  render(<PortfolioScreen organizationId={ORGANIZATION_ID} />, { wrapper });
  return { requests, queryClient };
}

const rowOf = (name: string | RegExp) => {
  const header = screen.getByRole("rowheader", { name });
  const row = header.closest("tr");
  if (row === null) throw new Error(`No row for ${name}`);
  return within(row);
};

beforeEach(() => {
  vi.stubEnv("TZ", "Europe/Kyiv");
  vi.useFakeTimers({ now: Date.parse(PRESET_NOW), toFake: ["Date"] });
});
afterEach(() => { cleanup(); vi.useRealTimers(); vi.unstubAllEnvs(); });

describe("portfolio presets across timezones", () => {
  it("«Сегодня» in Kyiv asks 2026-11-12 once: Tokyo's day is under way, Los Angeles' has not started, the total is incomplete", async () => {
    const { requests } = renderPortfolio(TODAY, () => ({ status: 200, body: tokyoAndLosAngeles }));
    await screen.findByRole("rowheader", { name: /^Токио: магазин/ });

    expect(requests.map((url) => Object.fromEntries(url.searchParams))).toEqual([
      { environment: "production", from: "2026-11-12", to: "2026-11-12", compare: "none" },
    ]);
    expect(rowOf(/^Токио: магазин/).getByText("Сутки проекта ещё идут")).toBeTruthy();
    expect(rowOf(/^Токио: магазин/).getByText(/^1\s290$/)).toBeTruthy();
    const losAngeles = rowOf(/^Лос-Анджелес: блог/);
    expect(losAngeles.getByText("Сутки проекта ещё не начались")).toBeTruthy();
    // Its zeros are an empty interval, not a fact about its traffic.
    expect(losAngeles.queryByText("0")).toBeNull();
    const total = rowOf(/^Итого по проектам/);
    expect(total.getByText(PORTFOLIO_INCOMPLETE_TEXT)).toBeTruthy();
    expect(total.getByText("Каждый проект — за эти даты по своему времени")).toBeTruthy();
  });

  it("both in Los Angeles: 422 period_in_future → exactly one repeat for 2026-11-11, explained with the date, no error", async () => {
    const { requests } = renderPortfolio(TODAY, (from) => from === "2026-11-12" ? refused : { status: 200, body: losAngelesPreviousDay });
    await screen.findByRole("rowheader", { name: /^Лос-Анджелес: магазин/ });

    expect(requests.map((url) => [url.searchParams.get("from"), url.searchParams.get("to")])).toEqual([
      ["2026-11-12", "2026-11-12"],
      ["2026-11-11", "2026-11-11"],
    ]);
    expect(screen.getByText("У ваших проектов этот день ещё не начался. Показаны предыдущие сутки: 11 нояб. 2026")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByText("Период ещё не начался")).toBeNull();
  });

  it("chosen dates in the future are not shifted: «Период ещё не начался» without a repeat", async () => {
    const { requests } = renderPortfolio({ kind: "custom", from: "2026-11-12", to: "2026-11-12" }, () => refused);
    await screen.findByText("Период ещё не начался");

    expect(requests).toHaveLength(1);
    expect(screen.queryByRole("rowheader")).toBeNull();
    expect(screen.queryByText(/У ваших проектов этот день ещё не начался/)).toBeNull();
  });

  it("a shifted day that is refused too stays refused: no second shift", async () => {
    const { requests } = renderPortfolio(TODAY, () => refused);
    await screen.findByText("Период ещё не начался");

    expect(requests.map((url) => url.searchParams.get("from"))).toEqual(["2026-11-12", "2026-11-11"]);
  });

  it("the cache key carries the browser's timezone and the dates it asked for", async () => {
    const { requests, queryClient } = renderPortfolio(TODAY, () => ({ status: 200, body: tokyoAndLosAngeles }));
    await waitFor(() => expect(requests).toHaveLength(1));
    expect(queryClient.getQueryCache().getAll().map((query) => query.queryKey)).toEqual([
      ["org", ORGANIZATION_ID, "portfolio", "env", "production", { timezone: KYIV, from: "2026-11-12", to: "2026-11-12", compare: "none", isPreset: true }],
    ]);
  });
});
