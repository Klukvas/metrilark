// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ReportBlock } from "@/components/reports/report-block";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import type { ProjectScope } from "@/lib/query/keys";
import { useReport, type ReportParams } from "@/lib/reports/report-queries";
import { AUTO_RETRY_CYCLES } from "@/lib/reports/use-retry-after";
import { ServicesContext, type AppServices } from "@/lib/services";

import { breakdownByDimension } from "../../fixtures/dto/breakdown-dimensions";

/**
 * Automatic repeats of a failed report through a real `QueryClient` (QA of
 * 4-01, MAJOR-1). react-query 5 puts a query without data back into `pending`
 * when it is asked again; the block must keep the failure on screen for that
 * time, so the countdown and its cycle limit (D4) survive the repeat, no
 * skeleton blinks in, and the alert is not announced anew on every cycle.
 */

const START = Date.parse("2026-11-11T10:00:00Z");
const SCOPE: ProjectScope = { organizationId: "org_test", projectId: "prj_test", environment: "production" };
const PARAMS: ReportParams = { range: { from: "2026-11-01", to: "2026-11-07" }, timezone: "Europe/Berlin", compare: "none", filters: [], goal: null };
const LOADING = { kind: "portfolio", label: "Загрузка отчёта" } as const;
const BROWSERS = breakdownByDimension.get("browser");

type Answer = { readonly status: number; readonly body: unknown; readonly headers?: Readonly<Record<string, string>> };

const unavailable: Answer = { status: 503, body: { code: "temporarily_unavailable", message: "Недоступно." }, headers: { "Retry-After": "2" } };
const restoring: Answer = { status: 503, body: { code: "reports_restoring", message: "Восстановление." }, headers: { "Retry-After": "30" } };
const queued: Answer = { status: 429, body: { code: "rate_limited", message: "Очередь.", scope: "organization" }, headers: { "Retry-After": "5" } };
const success: Answer = { status: 200, body: BROWSERS };

beforeEach(() => { vi.useFakeTimers({ now: START }); });
afterEach(() => { cleanup(); vi.useRealTimers(); });

/** Every answer takes this long, as over a real network: a repeat is visibly in flight for a while. */
const LATENCY_MS = 300;

/** Enough for one answer to arrive and be rendered. */
const ANSWERED_MS = LATENCY_MS + 100;

const advance = async (milliseconds: number) => { await act(async () => { await vi.advanceTimersByTimeAsync(milliseconds); }); };

function Harness() {
  const query = useReport(SCOPE, { operation: "breakdown", params: { ...PARAMS, dimension: "browser", limit: 10 } });
  return <section aria-label="Браузеры">
    <ReportBlock query={query} loading={LOADING} render={() => <table><tbody><tr><th scope="row">Данные</th></tr></tbody></table>} />
  </section>;
}

function setup(firstAnswer: Answer) {
  let answer = firstAnswer;
  let requests = 0;
  const fetchImpl = (): Promise<Response> => {
    requests += 1;
    const { body, status, headers } = answer;
    return new Promise((resolve) => {
      setTimeout(() => resolve(new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json", ...headers } })), LATENCY_MS);
    });
  };
  const queryClient = new QueryClient();
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  render(<Harness />, { wrapper });
  return { requests: () => requests, answerWith: (next: Answer) => { answer = next; } };
}

const block = () => screen.getByRole("region", { name: "Браузеры" });
const skeleton = () => within(block()).queryByRole("status", { name: LOADING.label });
const alertOf = () => within(block()).getByRole("alert");
const titleOf = (title: string) => within(block()).getByText(title);

/** Walks the clock in small steps and checks the block never leaves its failure for a skeleton. */
async function walk(milliseconds: number, title: string, step = 250): Promise<HTMLElement> {
  const shown = alertOf();
  expect(shown.textContent).toBe(title);
  for (let elapsed = 0; elapsed < milliseconds; elapsed += step) {
    await advance(step);
    expect(skeleton(), `skeleton at +${elapsed + step} ms`).toBeNull();
    // The same node: the alert is not inserted again, so it is not announced again.
    expect(alertOf(), `alert replaced at +${elapsed + step} ms`).toBe(shown);
    expect(titleOf(title)).toBe(shown);
  }
  return shown;
}

describe("automatic repeats of a failed report through a real QueryClient", () => {
  it("503 temporarily_unavailable: one request and at most three repeats, the failure on screen all the time, then «Повторить»", async () => {
    const { requests, answerWith } = setup(unavailable);
    await advance(ANSWERED_MS);
    expect(within(block()).getByText("Временно недоступно")).toBeTruthy();
    expect(requests()).toBe(1);

    await walk(120_000, "Временно недоступно");
    expect(requests()).toBe(1 + AUTO_RETRY_CYCLES);
    const retry = within(block()).getByRole("button", { name: "Повторить" });
    expect(retry.hasAttribute("disabled")).toBe(false);

    answerWith(success);
    fireEvent.click(retry);
    await advance(ANSWERED_MS);
    expect(requests()).toBe(2 + AUTO_RETRY_CYCLES);
    expect(within(block()).getByRole("table")).toBeTruthy();
  });

  it("503 reports_restoring repeats after each Retry-After while the tab is visible, without a skeleton between the repeats", async () => {
    const { requests } = setup(restoring);
    await advance(ANSWERED_MS);
    expect(requests()).toBe(1);
    await walk(95_000, "Отчёты восстанавливаются после сбоя", 1_000);
    expect(requests()).toBe(4);
  });

  it("429 of the queue: after the query's own three repeats, «Повторить» keeps «Отчёты в очереди» on screen during the next round", async () => {
    const { requests } = setup(queued);
    await advance(ANSWERED_MS);
    // The query repeats the queue itself (D5) before the block shows it.
    for (let repeat = 0; repeat < 3; repeat += 1) await advance(5_100 + ANSWERED_MS);
    expect(requests()).toBe(4);
    expect(within(block()).getByText("Отчёты в очереди")).toBeTruthy();
    await walk(6_000, "Отчёты в очереди");
    expect(requests()).toBe(4);

    fireEvent.click(within(block()).getByRole("button", { name: "Повторить" }));
    await walk(18_000, "Отчёты в очереди", 200);
    expect(requests()).toBe(8);
  });
});
