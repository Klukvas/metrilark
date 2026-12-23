// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import type { ProjectScope } from "@/lib/query/keys";
import { reportQueryKey, useDimensions, useRangeEstimate, useReport, type FunnelReportParams, type GoalsReportParams, type ReportParams, type ReportRequest } from "@/lib/reports/report-queries";
import { REPORT_QUEUE_RETRY_LIMIT } from "@/lib/reports/retry-policy";
import type { Report } from "@/lib/reports/types";
import { ServicesContext, type AppServices } from "@/lib/services";
import { useReportRange } from "@/lib/reports/use-report-range";
import { parseFunnelId, parseGoalId } from "@/lib/url/ids";
import type { Period } from "@/lib/url/report-state";

import { errors } from "../../fixtures/dto/errors";
import { overview } from "../../fixtures/dto/overview";

afterEach(() => { cleanup(); vi.useRealTimers(); });

const BASE_URL = "https://app.test/api";
const SCOPE: ProjectScope = { organizationId: "org_01j3tw4000e00800000000005h", projectId: "prj_01j3tw4000e008000000000051", environment: "production" };
const GOAL = parseGoalId("goal_01j3tw4000e008000000001g01");
const FUNNEL = parseFunnelId("fnl_01j3tw4000e008000000001w01");
if (FUNNEL === null) throw new Error("The funnel id must be a valid TypeID");
const BASE: ReportParams = { range: { from: "2026-11-01", to: "2026-11-07" }, timezone: "Europe/Kyiv", compare: "previous_period", filters: ["path:is:/pricing"], goal: GOAL };
const firstCase = overview.cases[0];
if (!firstCase) throw new Error("Missing overview fixture");
const report: Report = firstCase.response;

const json = (status: number, body: unknown, headers: Readonly<Record<string, string>> = {}) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json", ...headers } });

interface Pending {
  readonly url: URL;
  readonly reply: (response: Response) => void;
}

/** A transport whose answers the test releases one by one, in any order. */
function setup() {
  const pending: Pending[] = [];
  const fetchImpl = (request: Request) => new Promise<Response>((resolve) => pending.push({ url: new URL(request.url), reply: resolve }));
  const queryClient = new QueryClient();
  const services: AppServices = { api: createApiClient(fetchImpl, BASE_URL), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return { pending, queryClient, wrapper };
}

const reportOf = (pageviews: number): Report => ({ ...report, data: { ...report.data, metrics: report.data.metrics?.map((metric) => (metric.key === "pageviews" ? { ...metric, value: pageviews } : metric)) ?? [] } });
const pageviewsOf = (data: Report | undefined) => data?.data.metrics?.find((metric) => metric.key === "pageviews")?.value;

const REQUESTS: readonly ReportRequest[] = [
  { operation: "overview", params: BASE },
  { operation: "timeseries", params: { ...BASE, metric: "visitors", interval: "week" } },
  { operation: "breakdown", params: { ...BASE, dimension: "browser", limit: 100, search: "fire" } },
];

describe("report query keys carry the scope and every parameter", () => {
  it("changing any one parameter changes the key", () => {
    const variants: readonly ReportRequest[] = [
      { operation: "overview", params: { ...BASE, range: { ...BASE.range, from: "2026-10-31" } } },
      { operation: "overview", params: { ...BASE, range: { ...BASE.range, to: "2026-11-08" } } },
      { operation: "overview", params: { ...BASE, timezone: "Etc/UTC" } },
      { operation: "overview", params: { ...BASE, compare: "none" } },
      { operation: "overview", params: { ...BASE, filters: [] } },
      { operation: "overview", params: { ...BASE, goal: null } },
      { operation: "timeseries", params: { ...BASE, metric: "visits", interval: "week" } },
      { operation: "timeseries", params: { ...BASE, metric: "visitors", interval: "day" } },
      { operation: "breakdown", params: { ...BASE, dimension: "os", limit: 100, search: "fire" } },
      { operation: "breakdown", params: { ...BASE, dimension: "browser", limit: 1000, search: "fire" } },
      { operation: "breakdown", params: { ...BASE, dimension: "browser", limit: 100 } },
    ];
    const keys = new Set([...REQUESTS, ...variants].map((request) => JSON.stringify(reportQueryKey(SCOPE, request))));
    expect(keys.size).toBe(REQUESTS.length + variants.length);
    const staging = JSON.stringify(reportQueryKey({ ...SCOPE, environment: "staging" }, { operation: "overview", params: BASE }));
    expect(keys.has(staging)).toBe(false);
  });

  it("starts with the project scope prefix, so a project or organization is dropped by prefix", () => {
    expect(reportQueryKey(SCOPE, { operation: "overview", params: BASE }).slice(0, 7)).toEqual(["org", SCOPE.organizationId, "project", SCOPE.projectId, "env", "production", "overview"]);
  });
});

describe("useReport", () => {
  it("sends every parameter of its operation and never the timezone", async () => {
    const { pending, wrapper } = setup();
    for (const request of REQUESTS) renderHook(() => useReport(SCOPE, request), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(3));
    const [overviewUrl, timeseriesUrl, breakdownUrl] = pending.map((item) => item.url);
    const common = "environment=production&from=2026-11-01&to=2026-11-07&compare=previous_period&filter=path%3Ais%3A%2Fpricing&goal_id=goal_01j3tw4000e008000000001g01";
    expect(overviewUrl?.pathname).toBe(`/api/v1/orgs/${SCOPE.organizationId}/projects/${SCOPE.projectId}/reports/overview`);
    expect(overviewUrl?.search).toBe(`?${common}`);
    expect(timeseriesUrl?.search).toBe(`?${common}&metric=visitors&interval=week`);
    expect(breakdownUrl?.pathname.endsWith("/reports/breakdown/browser")).toBe(true);
    expect(breakdownUrl?.search).toBe(`?${common}&limit=100&search=fire`);
  });

  it("waits for the project timezone before fetching", async () => {
    const { pending, wrapper } = setup();
    const { result } = renderHook(() => useReport(SCOPE, { operation: "overview", params: { ...BASE, timezone: null } }), { wrapper });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)); });
    expect(pending).toHaveLength(0);
    expect(result.current.fetchStatus).toBe("idle");
  });

  it("an answer arriving after a newer one never reaches the cache or the screen", async () => {
    const { pending, queryClient, wrapper } = setup();
    const first: ReportRequest = { operation: "overview", params: BASE };
    const second: ReportRequest = { operation: "overview", params: { ...BASE, range: { from: "2026-10-01", to: "2026-10-31" } } };
    const { result, rerender } = renderHook(({ request }) => useReport(SCOPE, request), { wrapper, initialProps: { request: first } });
    await waitFor(() => expect(pending).toHaveLength(1));
    rerender({ request: second });
    await waitFor(() => expect(pending).toHaveLength(2));
    await act(async () => { pending[1]?.reply(json(200, reportOf(222))); await Promise.resolve(); });
    await waitFor(() => expect(pageviewsOf(result.current.data)).toBe(222));
    await act(async () => { pending[0]?.reply(json(200, reportOf(111))); await new Promise((resolve) => setTimeout(resolve, 10)); });
    expect(pageviewsOf(result.current.data)).toBe(222);
    expect(pageviewsOf(queryClient.getQueryData(reportQueryKey(SCOPE, second)))).toBe(222);
    // The abandoned request was cancelled with its signal: its late answer lands nowhere.
    expect(queryClient.getQueryData(reportQueryKey(SCOPE, first))).toBeUndefined();
  });

  it("a change of filters only keeps the previous result as placeholder until the new one arrives", async () => {
    const { pending, wrapper } = setup();
    const { result, rerender } = renderHook(({ params }) => useReport(SCOPE, { operation: "overview", params }), { wrapper, initialProps: { params: BASE } });
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => { pending[0]?.reply(json(200, reportOf(111))); await Promise.resolve(); });
    await waitFor(() => expect(pageviewsOf(result.current.data)).toBe(111));
    rerender({ params: { ...BASE, filters: ["path:is:/pricing", "browser:is:Firefox"] } });
    expect(result.current.isPlaceholderData).toBe(true);
    expect(pageviewsOf(result.current.data)).toBe(111);
    await waitFor(() => expect(pending).toHaveLength(2));
    await act(async () => { pending[1]?.reply(json(200, reportOf(333))); await Promise.resolve(); });
    await waitFor(() => expect(pageviewsOf(result.current.data)).toBe(333));
    expect(result.current.isPlaceholderData).toBe(false);
    // Any other change shows loading instead of the old numbers.
    rerender({ params: { ...BASE, filters: ["path:is:/pricing", "browser:is:Firefox"], compare: "none" } });
    expect(result.current.data).toBeUndefined();
  });

  it("the organization's report queue (429) is repeated not before Retry-After, at most three times", async () => {
    vi.useFakeTimers();
    const queue = errors.cases.find((item) => item.id === "err-rate-limited-org");
    if (!queue) throw new Error("Missing err-rate-limited-org");
    const retryAfterMs = Number(queue.headers["Retry-After"]) * 1_000;
    const { pending, wrapper } = setup();
    const { result } = renderHook(() => useReport(SCOPE, { operation: "overview", params: BASE }), { wrapper });
    const advance = (milliseconds: number) => act(async () => { await vi.advanceTimersByTimeAsync(milliseconds); });
    await advance(0);
    for (let attempt = 0; attempt <= REPORT_QUEUE_RETRY_LIMIT; attempt += 1) {
      expect(pending).toHaveLength(attempt + 1);
      await act(async () => { pending[attempt]?.reply(json(queue.status, queue.response, queue.headers)); await vi.advanceTimersByTimeAsync(0); });
      if (attempt === REPORT_QUEUE_RETRY_LIMIT) break;
      await advance(retryAfterMs - 1);
      expect(pending).toHaveLength(attempt + 1);
      await advance(101);
    }
    expect(pending).toHaveLength(REPORT_QUEUE_RETRY_LIMIT + 1);
    expect(result.current.isError).toBe(true);
  });

  it("any other API answer is final at the query level", async () => {
    const { pending, wrapper } = setup();
    const { result } = renderHook(() => useReport(SCOPE, { operation: "overview", params: BASE }), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => { pending[0]?.reply(json(429, { code: "rate_limited", message: "Слишком много запросов.", scope: "project" }, { "Retry-After": "1" })); await Promise.resolve(); });
    await waitFor(() => expect(result.current.isError).toBe(true));
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)); });
    expect(pending).toHaveLength(1);
  });
});

describe("useReport mounted again", () => {
  const restoring = () => json(503, { code: "reports_restoring", message: "Отчёты восстанавливаются." }, { "Retry-After": "30" });

  it("does not ask again before Retry-After of the cached failure, and does after it", async () => {
    const { pending, wrapper } = setup();
    const first = renderHook(() => useReport(SCOPE, { operation: "overview", params: BASE }), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => { pending[0]?.reply(restoring()); await Promise.resolve(); });
    await waitFor(() => expect(first.result.current.isError).toBe(true));
    first.unmount();

    const again = renderHook(() => useReport(SCOPE, { operation: "overview", params: BASE }), { wrapper });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)); });
    expect(again.result.current.isError).toBe(true);
    expect(pending).toHaveLength(1);
    again.unmount();

    const errorUpdatedAt = again.result.current.errorUpdatedAt;
    vi.useFakeTimers({ now: errorUpdatedAt + 30_001, toFake: ["Date"] });
    renderHook(() => useReport(SCOPE, { operation: "overview", params: BASE }), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(2));
  });

  it("a failure without Retry-After is asked again on mount as before", async () => {
    const { pending, wrapper } = setup();
    const first = renderHook(() => useReport(SCOPE, { operation: "overview", params: BASE }), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => { pending[0]?.reply(json(500, { code: "internal_error", message: "Ошибка." })); await Promise.resolve(); });
    await waitFor(() => expect(first.result.current.isError).toBe(true));
    first.unmount();
    renderHook(() => useReport(SCOPE, { operation: "overview", params: BASE }), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(2));
  });
});

describe("useDimensions and useRangeEstimate", () => {
  it("listDimensions is read per project and environment", async () => {
    const { pending, wrapper } = setup();
    renderHook(() => useDimensions(SCOPE), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(1));
    expect(`${pending[0]?.url.pathname}${pending[0]?.url.search}`).toBe(`/api/v1/orgs/${SCOPE.organizationId}/projects/${SCOPE.projectId}/dimensions?environment=production`);
  });

  it("the estimate is asked only when the caller enables it, with the report it is for", async () => {
    const { pending, wrapper } = setup();
    const params = { ...BASE, report: "timeseries" as const, metric: "visitors" as const, interval: "hour" as const };
    const { rerender } = renderHook(({ isEnabled }) => useRangeEstimate(SCOPE, params, isEnabled), { wrapper, initialProps: { isEnabled: false } });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)); });
    expect(pending).toHaveLength(0);
    rerender({ isEnabled: true });
    await waitFor(() => expect(pending).toHaveLength(1));
    expect(pending[0]?.url.pathname.endsWith("/reports/range-estimate")).toBe(true);
    expect(pending[0]?.url.searchParams.get("report")).toBe("timeseries");
    expect(pending[0]?.url.searchParams.get("interval")).toBe("hour");
    expect(pending[0]?.url.searchParams.get("metric")).toBe("visitors");
  });
});

describe("goals and funnel reports", () => {
  const GOALS_PARAMS: GoalsReportParams = { range: BASE.range, timezone: BASE.timezone, compare: BASE.compare, filters: BASE.filters };
  const FUNNEL_PARAMS: FunnelReportParams = { range: BASE.range, timezone: BASE.timezone, filters: BASE.filters, funnelId: FUNNEL };
  const GOALS: ReportRequest = { operation: "goals", params: GOALS_PARAMS };
  const FUNNEL_REQUEST: ReportRequest = { operation: "funnel", params: FUNNEL_PARAMS };

  it("every parameter they send is in the key", () => {
    const variants: readonly ReportRequest[] = [
      GOALS, FUNNEL_REQUEST,
      { operation: "goals", params: { ...GOALS_PARAMS, range: { ...GOALS_PARAMS.range, from: "2026-10-31" } } },
      { operation: "goals", params: { ...GOALS_PARAMS, range: { ...GOALS_PARAMS.range, to: "2026-11-08" } } },
      { operation: "goals", params: { ...GOALS_PARAMS, timezone: "Etc/UTC" } },
      { operation: "goals", params: { ...GOALS_PARAMS, compare: "none" } },
      { operation: "goals", params: { ...GOALS_PARAMS, filters: [] } },
      { operation: "funnel", params: { ...FUNNEL_PARAMS, range: { ...FUNNEL_PARAMS.range, from: "2026-10-31" } } },
      { operation: "funnel", params: { ...FUNNEL_PARAMS, timezone: "Etc/UTC" } },
      { operation: "funnel", params: { ...FUNNEL_PARAMS, filters: [] } },
      { operation: "funnel", params: { ...FUNNEL_PARAMS, funnelId: parseFunnelId("fnl_01j3tw4000e008000000001w02") ?? FUNNEL } },
    ];
    const keys = new Set(variants.map((request) => JSON.stringify(reportQueryKey(SCOPE, request))));
    expect(keys.size).toBe(variants.length);
    expect(reportQueryKey(SCOPE, GOALS).slice(0, 7)).toEqual(["org", SCOPE.organizationId, "project", SCOPE.projectId, "env", "production", "goals"]);
    expect(reportQueryKey(SCOPE, FUNNEL_REQUEST)[7]).toMatchObject({ funnel: FUNNEL });
    expect(JSON.stringify(reportQueryKey({ ...SCOPE, environment: "staging" }, GOALS))).not.toBe(JSON.stringify(reportQueryKey(SCOPE, GOALS)));
  });

  it("send their own parameters: no goal_id anywhere, no comparison for a funnel", async () => {
    const { pending, wrapper } = setup();
    renderHook(() => useReport(SCOPE, GOALS), { wrapper });
    renderHook(() => useReport(SCOPE, FUNNEL_REQUEST), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(2));
    const [goalsUrl, funnelUrl] = pending.map((item) => item.url);
    const project = `/api/v1/orgs/${SCOPE.organizationId}/projects/${SCOPE.projectId}`;
    expect(goalsUrl?.pathname).toBe(`${project}/reports/goals`);
    expect(goalsUrl?.search).toBe("?environment=production&from=2026-11-01&to=2026-11-07&compare=previous_period&filter=path%3Ais%3A%2Fpricing");
    expect(funnelUrl?.pathname).toBe(`${project}/reports/funnels/${FUNNEL}`);
    expect(funnelUrl?.search).toBe("?environment=production&from=2026-11-01&to=2026-11-07&filter=path%3Ais%3A%2Fpricing");
  });

  it("a change of filters keeps the previous funnel on screen, a change of funnel does not", async () => {
    const { pending, wrapper } = setup();
    const { result, rerender } = renderHook(({ request }) => useReport(SCOPE, request), { wrapper, initialProps: { request: FUNNEL_REQUEST } });
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => { pending[0]?.reply(json(200, reportOf(5))); await Promise.resolve(); });
    await waitFor(() => expect(result.current.data).toBeDefined());
    rerender({ request: { operation: "funnel", params: { ...FUNNEL_PARAMS, filters: [] } } });
    expect(result.current.isPlaceholderData).toBe(true);
    const other = parseFunnelId("fnl_01j3tw4000e008000000001w02") ?? FUNNEL;
    rerender({ request: { operation: "funnel", params: { ...FUNNEL_PARAMS, funnelId: other } } });
    expect(result.current.data).toBeUndefined();
  });
});

describe("useReport at the project's midnight", () => {
  const PRESET: Period = { kind: "preset", preset: "7d" };
  const BEFORE_MIDNIGHT = new Date("2026-12-15T21:59:50Z");
  const AFTER_MIDNIGHT = new Date("2026-12-15T22:00:05Z");
  const ARRIVED = (data: Report | undefined) => pageviewsOf(data);

  /** The screen's own wiring: the dates come from the shared day, the report from the query. */
  const screen = (period: Period) => () => {
    const range = useReportRange(period, "Europe/Kyiv");
    return { range, query: useReport(SCOPE, { operation: "overview", params: { range, timezone: "Europe/Kyiv", compare: "none", filters: [], goal: null } }) };
  };
  /** Moves the clock over midnight as a woken-up tab sees it: no timer has fired yet. */
  const passMidnight = () => {
    vi.setSystemTime(AFTER_MIDNIGHT);
    act(() => { document.dispatchEvent(new Event("visibilitychange")); });
  };

  it("keeps the data on screen while the new dates load, asks once, and switches the range with the data", async () => {
    vi.useFakeTimers({ now: BEFORE_MIDNIGHT, toFake: ["Date"] });
    const { pending, wrapper } = setup();
    const { result } = renderHook(screen(PRESET), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(1));
    expect(pending[0]?.url.searchParams.get("to")).toBe("2026-12-15");
    await act(async () => { pending[0]?.reply(json(200, reportOf(111))); await Promise.resolve(); });
    await waitFor(() => expect(ARRIVED(result.current.query.data)).toBe(111));

    passMidnight();
    expect(result.current.range).toEqual({ from: "2026-12-10", to: "2026-12-16" });
    expect(result.current.query.isPlaceholderData).toBe(true);
    expect(ARRIVED(result.current.query.data)).toBe(111);
    await waitFor(() => expect(pending).toHaveLength(2));
    expect(pending[1]?.url.searchParams.get("from")).toBe("2026-12-10");
    expect(pending[1]?.url.searchParams.get("to")).toBe("2026-12-16");
    await act(async () => { pending[1]?.reply(json(200, reportOf(222))); await Promise.resolve(); });
    await waitFor(() => expect(ARRIVED(result.current.query.data)).toBe(222));
    expect(result.current.query.isPlaceholderData).toBe(false);
    expect(pending).toHaveLength(2);
  });

  it("keeps a failure on screen until the new request settles, then gives the new dates their own budget", async () => {
    vi.useFakeTimers({ now: BEFORE_MIDNIGHT, toFake: ["Date"] });
    const { pending, wrapper } = setup();
    const { result } = renderHook(screen(PRESET), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => { pending[0]?.reply(json(500, { code: "internal_error", message: "Failed" })); await Promise.resolve(); });
    await waitFor(() => expect(result.current.query.isError).toBe(true));
    const failure = result.current.query.error;
    const failedAt = result.current.query.errorUpdatedAt;

    passMidnight();
    await waitFor(() => expect(pending).toHaveLength(2));
    // The new key is pending, and the screen still shows the failure it had, with no skeleton in between.
    expect(result.current.query.data).toBeUndefined();
    expect(result.current.query.isError).toBe(true);
    expect(result.current.query.error).toBe(failure);
    expect(result.current.query.errorUpdatedAt).toBe(failedAt);
    await act(async () => { pending[1]?.reply(json(200, reportOf(222))); await Promise.resolve(); });
    await waitFor(() => expect(ARRIVED(result.current.query.data)).toBe(222));
    expect(result.current.query.isError).toBe(false);
    expect(pending).toHaveLength(2);
  });

  it("a failure of the new request replaces the carried one with its own", async () => {
    vi.useFakeTimers({ now: BEFORE_MIDNIGHT, toFake: ["Date"] });
    const { pending, wrapper } = setup();
    const { result } = renderHook(screen(PRESET), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => { pending[0]?.reply(json(500, { code: "internal_error", message: "Failed" })); await Promise.resolve(); });
    await waitFor(() => expect(result.current.query.isError).toBe(true));
    const first = result.current.query.error;
    passMidnight();
    await waitFor(() => expect(pending).toHaveLength(2));
    await act(async () => { pending[1]?.reply(json(500, { code: "internal_error", message: "Failed again" })); await Promise.resolve(); });
    await waitFor(() => expect(result.current.query.error).not.toBe(first));
    expect(result.current.query.isError).toBe(true);
    expect(pending).toHaveLength(2);
  });

  it("a period the user chose never rolls: no new request at midnight, the same data", async () => {
    vi.useFakeTimers({ now: BEFORE_MIDNIGHT, toFake: ["Date"] });
    const { pending, wrapper } = setup();
    const { result } = renderHook(screen({ kind: "custom", from: "2026-11-01", to: "2026-11-07" }), { wrapper });
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => { pending[0]?.reply(json(200, reportOf(111))); await Promise.resolve(); });
    await waitFor(() => expect(ARRIVED(result.current.query.data)).toBe(111));
    passMidnight();
    await act(async () => { await Promise.resolve(); });
    expect(result.current.range).toEqual({ from: "2026-11-01", to: "2026-11-07" });
    expect(result.current.query.isPlaceholderData).toBe(false);
    expect(pending).toHaveLength(1);
  });

  it("a period the user picks after midnight shows loading, not the old numbers", async () => {
    vi.useFakeTimers({ now: BEFORE_MIDNIGHT, toFake: ["Date"] });
    const { pending, wrapper } = setup();
    const { result, rerender } = renderHook(({ period }) => screen(period)(), { wrapper, initialProps: { period: PRESET } });
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => { pending[0]?.reply(json(200, reportOf(111))); await Promise.resolve(); });
    await waitFor(() => expect(ARRIVED(result.current.query.data)).toBe(111));
    passMidnight();
    await waitFor(() => expect(pending).toHaveLength(2));
    await act(async () => { pending[1]?.reply(json(200, reportOf(222))); await Promise.resolve(); });
    await waitFor(() => expect(ARRIVED(result.current.query.data)).toBe(222));
    rerender({ period: { kind: "preset", preset: "31d" } });
    expect(result.current.query.data).toBeUndefined();
  });
});
