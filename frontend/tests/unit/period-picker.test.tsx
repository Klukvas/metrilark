// @vitest-environment jsdom
import rangeEstimateFixture from "@fixtures/dto/range-estimate.json";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState, type ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { PeriodPicker, PeriodSlots } from "@/components/reports/period-picker";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import type { ProjectScope } from "@/lib/query/keys";
import type { RangeEstimate } from "@/lib/reports/report-queries";
import { ServicesContext, type AppServices } from "@/lib/services";
import { formatDayRange } from "@/lib/time/format";
import { resolvePeriod } from "@/lib/url/period";
import { DEFAULT_REPORT_STATE, type ReportState } from "@/lib/url/report-state";

import { errors } from "../../fixtures/dto/errors";
import { expectNoAxeViolations } from "./support/axe";

afterEach(cleanup);

const TIMEZONE = "Europe/Kyiv";
const SCOPE: ProjectScope = { organizationId: "org_01j3tw4000e00800000000005h", projectId: "prj_01j3tw4000e008000000000051", environment: "production" };
const ALLOWED_OVERVIEW: RangeEstimate = { report: "overview", route: "aggregates", allowed: true };
const ALLOWED_SERIES: RangeEstimate = { report: "timeseries", route: "aggregates", allowed: true };

function estimateCase(id: string): RangeEstimate {
  const found = rangeEstimateFixture.cases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing range estimate case ${id}`);
  return found.response as RangeEstimate;
}
/** `history_not_retained` with an offer, and the same refusal for a period wholly before the aggregates: no offer. */
const HISTORY_WITH_OFFER = estimateCase("range-before-aggregates");
const HISTORY_WITHOUT_OFFER: RangeEstimate = { report: HISTORY_WITH_OFFER.report, route: HISTORY_WITH_OFFER.route, allowed: false, limit_reason: "history_not_retained" };
const RAW_DENIED_SERIES: RangeEstimate = { ...estimateCase("range-breakdown-raw-denied"), report: "timeseries" };

const json = (status: number, body: unknown, headers: Readonly<Record<string, string>> = {}) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json", ...headers } });

type Answer = (url: URL) => Response | Promise<Response>;
const answerBoth = (overview: RangeEstimate, series: RangeEstimate): Answer => (url) => json(200, url.searchParams.get("report") === "overview" ? overview : series);

function setup(answer: Answer, initial: Partial<ReportState> = {}) {
  const requests: URL[] = [];
  const fetchImpl = (request: Request) => {
    const url = new URL(request.url);
    requests.push(url);
    return Promise.resolve(answer(url));
  };
  const queryClient = new QueryClient();
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const changes: ReportState[] = [];
  function Harness() {
    const [state, setState] = useState<ReportState>({ ...DEFAULT_REPORT_STATE, ...initial });
    return <PeriodPicker scope={SCOPE} timezone={TIMEZONE} state={state} onChange={(next) => { changes.push(next); setState(next); }} />;
  }
  const wrap = (children: ReactNode) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  const view = render(wrap(<main><PeriodSlots><Harness /></PeriodSlots></main>));
  return { ...view, requests, changes };
}

const preset = (name: string) => screen.getByRole("button", { name });
const datesButton = () => screen.getByRole("button", { name: /^Свои даты: / });
const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });

describe("PeriodPicker", () => {
  it("keeps the live region in the accessibility tree while it is empty, so a later message is announced", () => {
    const { container } = setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES));
    const region = container.querySelector('[aria-live="polite"]');
    expect(region).not.toBeNull();
    expect(region?.childElementCount).toBe(0);
    expect(region?.className).not.toMatch(/hidden|invisible|sr-only/);
    expect(region?.closest("[hidden], [aria-hidden='true']")).toBeNull();
  });

  it("applies a short period without filters at once, with no estimate", async () => {
    const { requests, changes } = setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES));
    fireEvent.click(preset("31 день"));
    await settle();
    expect(requests).toEqual([]);
    expect(changes.map((state) => state.period)).toEqual([{ kind: "preset", preset: "31d" }]);
    expect(preset("31 день").getAttribute("aria-pressed")).toBe("true");
    expect(preset("7 дней").getAttribute("aria-pressed")).toBe("false");
  });

  it("estimates a period over 31 days for the overview and the current series, then applies it when allowed", async () => {
    const { requests, changes } = setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES), { metric: "visitors", compare: "previous_period" });
    fireEvent.click(preset("90 дней"));
    expect(screen.getByText("Проверяем, можно ли построить отчёт за этот период…")).toBeTruthy();
    await waitFor(() => expect(changes).toHaveLength(1));
    const range = resolvePeriod({ kind: "preset", preset: "90d" }, TIMEZONE, new Date());
    expect(requests.map((url) => Object.fromEntries(url.searchParams))).toEqual([
      { environment: "production", from: range.from, to: range.to, compare: "previous_period", report: "overview" },
      { environment: "production", from: range.from, to: range.to, compare: "previous_period", report: "timeseries", metric: "visitors", interval: "day" },
    ]);
    expect(changes[0]?.period).toEqual({ kind: "preset", preset: "90d" });
    expect(screen.queryByText(/Проверяем/)).toBeNull();
  });

  it("estimates a short period too when it has filters or is by the hour", async () => {
    const withFilters = setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES), { filters: ["path:is:/pricing"] });
    fireEvent.click(preset("Сегодня"));
    await waitFor(() => expect(withFilters.changes).toHaveLength(1));
    expect(withFilters.requests.map((url) => url.searchParams.getAll("filter"))).toEqual([["path:is:/pricing"], ["path:is:/pricing"]]);
    cleanup();
    const hourly = setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES), { interval: "hour" });
    fireEvent.click(preset("Сегодня"));
    await waitFor(() => expect(hourly.changes).toHaveLength(1));
    expect(hourly.requests[1]?.searchParams.get("interval")).toBe("hour");
  });

  it("drops the hourly interval for a period over 31 days", async () => {
    const { requests, changes } = setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES), { interval: "hour" });
    fireEvent.click(preset("12 месяцев"));
    await waitFor(() => expect(changes).toHaveLength(1));
    expect(requests[1]?.searchParams.get("interval")).toBe("day");
    expect(changes[0]?.interval).toBe("day");
  });

  it("a refusal with an allowed period offers exactly one button that shows it and takes the focus to the period", async () => {
    const { container, changes } = setup(answerBoth(ALLOWED_OVERVIEW, RAW_DENIED_SERIES));
    fireEvent.click(preset("12 месяцев"));
    const offer = await screen.findByRole("button", { name: "Показать за 8\u00A0окт.\u00A0– 10\u00A0нояб.\u00A02026" });
    expect(changes).toEqual([]);
    expect(screen.getByText("Период недоступен")).toBeTruthy();
    expect(screen.getByText("Период слишком велик для этого отчёта. Отчёт можно построить за 8 окт. – 10 нояб. 2026.")).toBeTruthy();
    expect(screen.getAllByRole("button", { name: /^Показать за/ })).toHaveLength(1);
    await expectNoAxeViolations(container);
    fireEvent.click(offer);
    expect(changes.map((state) => state.period)).toEqual([{ kind: "custom", from: "2026-10-08", to: "2026-11-10" }]);
    expect(screen.queryByText("Период недоступен")).toBeNull();
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Свои даты: 8\u00A0окт.\u00A0– 10\u00A0нояб.\u00A02026" }));
  });

  it("offers the period both reports allow when both refuse", async () => {
    const overview: RangeEstimate = { ...ALLOWED_OVERVIEW, allowed: false, limit_reason: "range_too_large", allowed_period: { from: "2026-09-01", to: "2026-11-10", max_days: 71 } };
    setup(answerBoth(overview, RAW_DENIED_SERIES));
    fireEvent.click(preset("12 месяцев"));
    expect(await screen.findByRole("button", { name: "Показать за 8\u00A0окт.\u00A0– 10\u00A0нояб.\u00A02026" })).toBeTruthy();
  });

  it("history_not_retained without an allowed period only explains, with no button to show it", async () => {
    const { changes } = setup(answerBoth(HISTORY_WITHOUT_OFFER, ALLOWED_SERIES));
    fireEvent.click(preset("12 месяцев"));
    expect(await screen.findByText("Данные за этот период уже не хранятся.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Показать за/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Оставить прежний период" }));
    expect(screen.queryByText("Период недоступен")).toBeNull();
    expect(changes).toEqual([]);
    expect(preset("7 дней").getAttribute("aria-pressed")).toBe("true");
  });

  it("history_not_retained with an allowed period offers it", async () => {
    setup(answerBoth(HISTORY_WITH_OFFER, ALLOWED_SERIES));
    fireEvent.click(preset("12 месяцев"));
    expect(await screen.findByText("Данные за начало периода уже не хранятся. Отчёт можно построить за 15–30 нояб. 2025.")).toBeTruthy();
  });

  it("applies the period when the estimate itself is unavailable: the reports answer for themselves", async () => {
    const unavailable = errors.cases.find((item) => item.id === "err-range-estimate-unavailable");
    if (!unavailable) throw new Error("Missing err-range-estimate-unavailable");
    const { changes } = setup(() => json(unavailable.status, unavailable.response, unavailable.headers));
    fireEvent.click(preset("90 дней"));
    await waitFor(() => expect(changes.map((state) => state.period)).toEqual([{ kind: "preset", preset: "90d" }]));
  });

  it("a later choice wins over an estimate still in flight", async () => {
    const gate = Promise.withResolvers<void>();
    const denied = answerBoth(ALLOWED_OVERVIEW, RAW_DENIED_SERIES);
    const { changes, requests } = setup(async (url) => { await gate.promise; return denied(url); });
    fireEvent.click(preset("12 месяцев"));
    await waitFor(() => expect(requests).toHaveLength(2));
    fireEvent.click(preset("Сегодня"));
    expect(changes.map((state) => state.period)).toEqual([{ kind: "preset", preset: "today" }]);
    gate.resolve();
    await settle();
    await settle();
    expect(changes).toHaveLength(1);
    expect(screen.queryByText("Период недоступен")).toBeNull();
    expect(screen.queryByText(/Проверяем/)).toBeNull();
  });

  it("own dates: a start after the end is marked on both fields, keeps the values and the focus on the start", async () => {
    const { changes } = setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES));
    fireEvent.click(datesButton());
    const from = screen.getByLabelText<HTMLInputElement>("С");
    const to = screen.getByLabelText<HTMLInputElement>("По");
    fireEvent.change(from, { target: { value: "2026-11-09" } });
    fireEvent.change(to, { target: { value: "2026-11-02" } });
    fireEvent.click(screen.getByRole("button", { name: "Применить даты" }));
    expect(changes).toEqual([]);
    for (const input of [from, to]) {
      expect(input.getAttribute("aria-invalid")).toBe("true");
      expect(document.getElementById(input.getAttribute("aria-describedby") ?? "")?.textContent).toBe("Дата начала должна быть не позже даты окончания.");
    }
    expect([from.value, to.value]).toEqual(["2026-11-09", "2026-11-02"]);
    expect(document.activeElement).toBe(from);
    fireEvent.change(to, { target: { value: "2026-11-10" } });
    expect(from.getAttribute("aria-invalid")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Применить даты" }));
    await settle();
    expect(changes.map((state) => state.period)).toEqual([{ kind: "custom", from: "2026-11-09", to: "2026-11-10" }]);
  });

  it("is operable from the keyboard: native buttons with their pressed state, and no axe violations", async () => {
    const { container } = setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES));
    const presets = within(screen.getByRole("group", { name: "Готовые периоды" })).getAllByRole("button");
    expect(presets.map((button) => [button.textContent, button.getAttribute("aria-pressed")])).toEqual([
      ["Сегодня", "false"], ["7 дней", "true"], ["31 день", "false"], ["90 дней", "false"], ["12 месяцев", "false"],
    ]);
    for (const button of presets) expect(button.getAttribute("tabindex")).toBeNull();
    await expectNoAxeViolations(container);
  });

  it("one dates button carries the resolved range, for a preset and for own dates", () => {
    setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES), { period: { kind: "custom", from: "2026-11-01", to: "2026-11-07" } });
    const button = datesButton();
    expect(button.textContent).toBe("Свои даты: 1–7\u00A0нояб.\u00A02026 ▾");
    expect(button.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText(/^Период:/)).toBeNull();
    expect(screen.queryByText("Свои даты", { selector: "summary" })).toBeNull();
    cleanup();
    setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES));
    const range = resolvePeriod({ kind: "preset", preset: "7d" }, TIMEZONE, new Date());
    expect(screen.getByRole("button", { name: `Свои даты: ${formatDayRange(range.from, range.to)}` }).getAttribute("aria-expanded")).toBe("false");
  });

  it("the dates button opens the form below, focuses «С», and Escape or applying closes it and returns the focus", async () => {
    const { changes } = setup(answerBoth(ALLOWED_OVERVIEW, ALLOWED_SERIES));
    fireEvent.click(datesButton());
    expect(datesButton().getAttribute("aria-expanded")).toBe("true");
    const from = screen.getByLabelText<HTMLInputElement>("С");
    expect(document.activeElement).toBe(from);
    expect(document.getElementById(datesButton().getAttribute("aria-controls") ?? "")?.contains(from)).toBe(true);
    fireEvent.keyDown(from, { key: "Escape" });
    expect(screen.queryByLabelText("С")).toBeNull();
    expect(document.activeElement).toBe(datesButton());
    fireEvent.click(datesButton());
    fireEvent.change(screen.getByLabelText("С"), { target: { value: "2026-11-02" } });
    fireEvent.change(screen.getByLabelText("По"), { target: { value: "2026-11-05" } });
    fireEvent.click(screen.getByRole("button", { name: "Применить даты" }));
    await settle();
    expect(changes.map((state) => state.period)).toEqual([{ kind: "custom", from: "2026-11-02", to: "2026-11-05" }]);
    expect(screen.queryByLabelText("С")).toBeNull();
    expect(document.activeElement).toBe(datesButton());
  });

  it("a refusal after a preset click with the form closed is shown and announced in the permanent live region", async () => {
    const { container } = setup(answerBoth(ALLOWED_OVERVIEW, RAW_DENIED_SERIES));
    const region = container.querySelector('[aria-live="polite"]');
    fireEvent.click(preset("12 месяцев"));
    await screen.findByText("Период недоступен");
    expect(container.querySelector('[aria-live="polite"]')).toBe(region);
    expect(region?.textContent).toContain("Период недоступен");
  });

  it("without the timezone the dates button says the period is loading and is disabled", () => {
    const queryClient = new QueryClient();
    const services: AppServices = { api: createApiClient(() => Promise.resolve(json(200, {})), "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
    render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><PeriodSlots>
      <PeriodPicker scope={SCOPE} timezone={null} state={DEFAULT_REPORT_STATE} onChange={() => undefined} />
    </PeriodSlots></QueryClientProvider></ServicesContext>);
    const button = screen.getByRole<HTMLButtonElement>("button", { name: "Период загружается" });
    expect(button.disabled).toBe(true);
  });
});
