// @vitest-environment jsdom
import { onlineManager, QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { secondaryButtonClass } from "@/components/controls";
import { BreakdownTable } from "@/components/reports/breakdown-table";
import { KpiGrid } from "@/components/reports/kpi-grid";
import { MetricChart } from "@/components/reports/metric-chart";
import { ReportBlock, type ReportBlockProps, type ReportQuery } from "@/components/reports/report-block";
import { ReportMeta } from "@/components/reports/report-meta";
import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { handleAccessLoss } from "@/lib/session/access-loss";
import type * as AccessLoss from "@/lib/session/access-loss";
import { createServices } from "@/lib/services";
import { staleMarkerText } from "@/lib/reports/freshness";
import type { Report } from "@/lib/reports/types";

import { HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { breakdown } from "../../fixtures/dto/breakdown";
import { breakdownZero } from "../../fixtures/dto/breakdown-reference";
import { allErrorCases, type ErrorCase } from "../../fixtures/dto/errors";
import { overview } from "../../fixtures/dto/overview";
import { overviewReference, overviewZero } from "../../fixtures/dto/overview-reference";
import { partial_error } from "../../fixtures/dto/partial-error";
import { timeseriesGaps } from "../../fixtures/dto/timeseries-reference";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

vi.mock("@/lib/session/access-loss", async (importOriginal) => ({
  ...await importOriginal<typeof AccessLoss>(),
  handleAccessLoss: vi.fn(() => Promise.resolve()),
}));

afterEach(() => { cleanup(); vi.useRealTimers(); });

const LOADING = { kind: "metrics", label: "Загрузка показателей" } as const;
const ZERO_OR_DATA = /Нет данных за период|Визиты|^0$/;
const metricsOf = (report: Report) => <><ReportMeta report={report} /><KpiGrid report={report} selected="pageviews" onSelect={() => undefined} goal={null} context={overview.context} /></>;
const breakdownOf = (report: Report) => (report.data.breakdown === undefined ? null : <BreakdownTable breakdown={report.data.breakdown} compare={false} compact />);

function caseById(id: string): ErrorCase {
  const found = allErrorCases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing error case ${id}`);
  return found;
}

/** The same path as a real answer: openapi-fetch result → `unwrap` → ApiError. */
function apiErrorOf(item: ErrorCase): ApiError {
  try {
    unwrap({ error: item.response, response: new Response(null, { status: item.status, headers: item.headers }) });
  } catch (error) {
    if (error instanceof ApiError) return error;
    throw error;
  }
  throw new Error(`${item.id} did not fail`);
}

function queryOf(state: Partial<ReportQuery>): ReportQuery {
  return { data: undefined, error: null, isError: false, isFetching: false, isPlaceholderData: false, errorUpdatedAt: 0, refetch: vi.fn(() => Promise.resolve()), ...state };
}

const failedQuery = (id: string, state: Partial<ReportQuery> = {}): ReportQuery =>
  queryOf({ isError: true, error: apiErrorOf(caseById(id)), errorUpdatedAt: Date.now(), ...state });

function renderBlock(query: ReportQuery, props: Partial<ReportBlockProps> = {}) {
  return render(<section aria-label="Показатели"><ReportBlock query={query} loading={LOADING} render={metricsOf} {...props} /></section>);
}

const advance = async (milliseconds: number) => { await act(async () => { await vi.advanceTimersByTimeAsync(milliseconds); }); };
/** The countdown re-arms its timer after each render, so the clock moves one rendered second at a time. */
const advanceSeconds = async (seconds: number) => { for (let second = 0; second < seconds; second += 1) await advance(1_000); };

/** A report read through a real `useQuery`, keyed by scope, with answers the test releases. */
function ScopedReport({ scope, answers, client }: { readonly scope: string; readonly answers: Map<string, PromiseWithResolvers<Report>>; readonly client: QueryClient }) {
  const query = useQuery({ queryKey: ["report", scope], queryFn: () => answers.get(scope)?.promise ?? Promise.reject(new Error("no answer")) }, client);
  return <ReportBlock query={query} loading={LOADING} render={(report) => <p>Проект {report.scope.project_id}</p>} />;
}

function withClient(client: QueryClient, children: ReactNode) {
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

describe("ReportBlock: shared states of stage-4-screens.md", () => {
  it("Загрузка: a steady skeleton; a new scope hides the old result at once and ignores a late answer", async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const answers = new Map([["prj_a", Promise.withResolvers<Report>()], ["prj_b", Promise.withResolvers<Report>()]]);
    const view = render(withClient(client, <ScopedReport scope="prj_a" answers={answers} client={client} />));
    expect(screen.getByRole("status", { name: "Загрузка показателей" }).getAttribute("aria-busy")).toBe("true");
    expect(screen.queryByText(ZERO_OR_DATA)).toBeNull();
    await expectNoAxeViolations(view.container);

    view.rerender(withClient(client, <ScopedReport scope="prj_b" answers={answers} client={client} />));
    await act(async () => { answers.get("prj_a")?.resolve({ ...overviewReference, scope: { ...overviewReference.scope, project_id: "prj_a" } }); await Promise.resolve(); });
    expect(screen.getByRole("status", { name: "Загрузка показателей" })).toBeTruthy();
    expect(screen.queryByText(/Проект prj_a/)).toBeNull();

    await act(async () => { answers.get("prj_b")?.resolve({ ...overviewReference, scope: { ...overviewReference.scope, project_id: "prj_b" } }); await Promise.resolve(); });
    expect(await screen.findByText("Проект prj_b")).toBeTruthy();
    expect(screen.queryByRole("status", { name: "Загрузка показателей" })).toBeNull();
    client.clear();
  });

  it("Пусто: a 200 with zeros explains «нет данных за период»", async () => {
    const view = renderBlock(queryOf({ data: overviewZero }));
    expect(screen.getByText("Нет данных за период.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Сбросить фильтры" })).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("Нет результатов: an empty 200 under active filters offers «Сбросить фильтры»", async () => {
    const onResetFilters = vi.fn();
    const view = renderBlock(queryOf({ data: breakdownZero }), { render: breakdownOf, filters: ["path:is:/pricing"], onResetFilters });
    expect(screen.getByText("Нет результатов")).toBeTruthy();
    expect(screen.queryByText("Нет данных за период.")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Сбросить фильтры" }));
    expect(onResetFilters).toHaveBeenCalledTimes(1);
    await expectNoAxeViolations(view.container);
  });

  it("Частичная ошибка: only the failed block has an error and a retry, the rest stays visible", async () => {
    const report = partial_error.cases[0]?.response;
    if (!report) throw new Error("Missing partial-error fixture");
    const query = queryOf({ data: report });
    const view = renderBlock(query);
    expect(screen.getByText("Сравнение с прошлым периодом: данные временно недоступны.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Визиты" })).toBeTruthy();
    expect(within(screen.getByRole("list", { name: "Частичные ошибки отчёта" })).getAllByRole("listitem")).toHaveLength(1);
    const retryBlock = screen.getByRole("button", { name: "Повторить этот блок — Сравнение с прошлым периодом" });
    expect(retryBlock.className.startsWith(secondaryButtonClass)).toBe(true);
    fireEvent.click(retryBlock);
    expect(query.refetch).toHaveBeenCalledTimes(1);
    await expectNoAxeViolations(view.container);
  });

  it("Частичная ошибка: internal_error of the comparison side names the server and keeps the breakdown (4-01 S0b)", async () => {
    const report = breakdown.cases.find((item) => item.id === "bd-foreign-comparison-internal-error")?.response;
    if (!report) throw new Error("Missing comparison-side internal_error fixture");
    const view = renderBlock(queryOf({ data: report }), { render: breakdownOf });
    expect(screen.getByText("Сравнение с прошлым периодом: не посчитано из-за ошибки сервера.")).toBeTruthy();
    expect(screen.getByText("Компьютер")).toBeTruthy();
    await expectNoAxeViolations(view.container);
  });

  it("Устарело: the block's own freshness marker is shown with the data, not instead of it", async () => {
    const stale = { ...overviewReference, generated_at: new Date(Date.parse(overviewReference.freshness.processed_until) + 600_000).toISOString() };
    const view = renderBlock(queryOf({ data: stale }));
    expect(screen.getByText(plain(staleMarkerText(stale) ?? "missing marker"))).toBeTruthy();
    expect(screen.getByRole("button", { name: "Визиты" })).toBeTruthy();
    await expectNoAxeViolations(view.container);
  });

  it("Нет прав: 403 insufficient_role says «Недостаточно прав» and keeps the organization's cache", async () => {
    const services = createServices(vi.fn(), "https://app.test/api");
    services.queryClient.setQueryData(["organization-data"], { kept: true });
    const failure = apiErrorOf(caseById("err-insufficient-role-primary-goal"));
    function Forbidden() {
      const query = useQuery({ queryKey: ["report", "forbidden"], queryFn: () => Promise.reject(failure), retry: false });
      return <ReportBlock query={query} loading={LOADING} render={metricsOf} />;
    }
    const view = render(withClient(services.queryClient, <Forbidden />));
    expect(await screen.findByText("Недостаточно прав")).toBeTruthy();
    expect(screen.getByText("Нужна роль «Администратор» или выше.")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
    expect(services.queryClient.getQueryData(["organization-data"])).toEqual({ kept: true });
    expect(handleAccessLoss).not.toHaveBeenCalled();
    await expectNoAxeViolations(view.container);
    services.queryClient.clear();
  });

  it("Не участник: 403 not_member hands over to the access-loss path and draws no UI of its own", async () => {
    const services = createServices(vi.fn(), "https://app.test/api");
    const failure = new ApiError(403, "not_member", "Нет доступа.", { wasOrganizationMember: true });
    function NotMember() {
      const query = useQuery({ queryKey: ["report", "not-member"], queryFn: () => Promise.reject(failure), retry: false });
      return <div data-testid="block"><ReportBlock query={query} loading={LOADING} render={metricsOf} />{query.isError ? <span>failed</span> : null}</div>;
    }
    render(withClient(services.queryClient, <NotMember />));
    await screen.findByText("failed");
    expect(handleAccessLoss).toHaveBeenCalledWith("not_member", expect.anything(), { fromOtherTab: false });
    expect(screen.getByTestId("block").textContent).toBe("failed");
    services.queryClient.clear();
  });

  it("Временная недоступность: 503 says «Временно недоступно», never zero, and repeats not before Retry-After", async () => {
    vi.useFakeTimers();
    const query = failedQuery("err-temporarily-unavailable");
    renderBlock(query);
    expect(screen.getByRole("alert").textContent).toBe("Временно недоступно");
    expect(screen.queryByText(ZERO_OR_DATA)).toBeNull();
    expect(screen.getByRole("button", { name: "Повторить" }).hasAttribute("disabled")).toBe(true);
    await advance(1_999);
    expect(query.refetch).not.toHaveBeenCalled();
    await advance(1);
    expect(query.refetch).toHaveBeenCalledTimes(1);
    vi.useRealTimers();
    await expectNoAxeViolations(document.body);
  });

  it("Отчёты восстанавливаются: 503 reports_restoring says so and repeats after Retry-After", async () => {
    vi.useFakeTimers();
    const query = failedQuery("err-reports-restoring");
    renderBlock(query);
    expect(screen.getByRole("alert").textContent).toBe("Отчёты восстанавливаются после сбоя");
    expect(screen.getByText("Повторим автоматически через 30 с")).toBeTruthy();
    await advance(29_999);
    expect(query.refetch).not.toHaveBeenCalled();
    await advance(1);
    expect(query.refetch).toHaveBeenCalledTimes(1);
    vi.useRealTimers();
    await expectNoAxeViolations(document.body);
  });

  it("Очередь отчётов: after the query's own repeats, «Повторить» opens at Retry-After and nothing repeats by itself", async () => {
    vi.useFakeTimers();
    const query = failedQuery("err-rate-limited-org");
    renderBlock(query);
    expect(screen.getByRole("alert").textContent).toBe("Отчёты в очереди");
    const button = screen.getByRole("button", { name: "Повторить" });
    expect(button.hasAttribute("disabled")).toBe(true);
    expect(screen.getByText("Повторить можно через 5 с")).toBeTruthy();
    await advanceSeconds(4);
    expect(screen.getByText("Повторить можно через 1 с")).toBeTruthy();
    expect(button.hasAttribute("disabled")).toBe(true);
    await advanceSeconds(1);
    expect(query.refetch).not.toHaveBeenCalled();
    expect(button.hasAttribute("disabled")).toBe(false);
    fireEvent.click(button);
    expect(query.refetch).toHaveBeenCalledTimes(1);
    vi.useRealTimers();
    await expectNoAxeViolations(document.body);
  });

  it("Период недоступен с allowed_period: one button «Показать за <период>», no retry", async () => {
    const onShowPeriod = vi.fn();
    const view = renderBlock(failedQuery("err-raw-not-retained-overview-filters"), { onShowPeriod });
    expect(screen.getByRole("status").textContent).toBe("Период недоступен");
    expect(screen.getAllByRole("button")).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Показать за 13\u00A0авг.\u00A0– 10\u00A0нояб.\u00A02026" }));
    expect(onShowPeriod).toHaveBeenCalledWith({ from: "2026-08-13", to: "2026-11-10", max_days: 90 });
    await expectNoAxeViolations(view.container);
  });

  it("Период недоступен без allowed_period: an explanation without any button", async () => {
    const view = renderBlock(failedQuery("err-history-not-retained-whole-period"), { onShowPeriod: vi.fn() });
    expect(screen.getByText("Данные за этот период уже не хранятся.")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("Период ещё не начался: 422 period_in_future explains without retry", async () => {
    const view = renderBlock(failedQuery("err-period-in-future"));
    expect(screen.getByRole("status").textContent).toBe("Период ещё не начался");
    expect(screen.queryByRole("button")).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("Разрыв данных: a gap day reads «Данные недоступны», not zero and not an empty report", async () => {
    if (!timeseriesGaps) throw new Error("Missing gaps fixture");
    const view = renderBlock(queryOf({ data: timeseriesGaps }), { render: (report) => <MetricChart report={report} interval="day" isHourAvailable onIntervalChange={() => undefined} />, loading: { kind: "chart", label: "Загрузка динамики" } });
    const table = screen.getByRole("table");
    expect(within(table).getAllByRole("cell", { name: "Данные недоступны" }).length).toBeGreaterThan(0);
    expect(screen.queryByText("Нет данных за период.")).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("Ошибка сервера: 500 internal_error is a screen error without the partial data it still holds", async () => {
    const renderReport = vi.fn(metricsOf);
    const query = failedQuery("err-internal-error", { data: overviewReference });
    const view = renderBlock(query, { render: renderReport });
    expect(screen.getByRole("alert").textContent).toBe("Ошибка сервера");
    expect(renderReport).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Повторить" }));
    expect(query.refetch).toHaveBeenCalledTimes(1);
    await expectNoAxeViolations(view.container);
  });
});

describe("ReportBlock: refused filter", () => {
  it.each(HOSTILE_STRINGS)("names the refused filter $name as text and links to its chip", async ({ value, visible }) => {
    const view = renderBlock(failedQuery("err-filter-not-allowed"), { filters: [`prop:plan:is:${value}`] });
    expect(screen.getByRole("status").textContent).toBe("Этот фильтр нельзя использовать");
    const link = screen.getByRole("link");
    expect(link.getAttribute("href")).toBe("#report-filter-0");
    // The chip's own wording, never the raw URL expression (QA 4-01, minor 2).
    expect(link.textContent).toBe(`Перейти к фильтру: Свойство plan равно ${visible}`);
    expect(link.querySelector("bdi")?.textContent).toBe(visible);
    expect(view.container.querySelectorAll("img, svg, script")).toHaveLength(0);
    await expectNoAxeViolations(view.container);
  });
});

describe("ReportBlock: refused built-in filter", () => {
  it("names the filter as its chip does, not as `browser:is:Chrome`", () => {
    renderBlock(failedQuery("err-filter-not-allowed"), { filters: ["browser:is:Chrome"] });
    expect(screen.getByRole("link").textContent).toBe("Перейти к фильтру: Браузер равно Chrome");
  });
});

describe("ReportBlock: a failed background refetch over data of the same scope", () => {
  it.each(["err-temporarily-unavailable", "err-reports-restoring", "err-rate-limited-org"])("keeps the data under «Не удалось обновить данные» for %s, with the button closed until Retry-After", async (id) => {
    vi.useFakeTimers();
    const query = failedQuery(id, { data: overviewReference });
    const view = renderBlock(query);
    expect(screen.getByRole("alert").textContent).toBe("Не удалось обновить данные");
    expect(screen.getByRole("button", { name: "Визиты" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Повторить" }).hasAttribute("disabled")).toBe(true);
    expect(view.container.querySelector("[aria-live='polite']")?.textContent).toMatch(/через \d+ с$/);
    vi.useRealTimers();
    await expectNoAxeViolations(view.container);
  });

  it("keeps the data offline and lets the user repeat at once", async () => {
    const query = queryOf({ data: overviewReference, isError: true, error: new TypeError("Failed to fetch"), errorUpdatedAt: Date.now() - 1 });
    onlineManager.setOnline(false);
    try {
      renderBlock(query);
      expect(screen.getByRole("alert").textContent).toBe("Не удалось обновить данные");
      expect(screen.getByRole("button", { name: "Визиты" })).toBeTruthy();
      const button = await screen.findByRole("button", { name: "Повторить" });
      await waitFor(() => expect(button.hasAttribute("disabled")).toBe(false));
      fireEvent.click(button);
      expect(query.refetch).toHaveBeenCalledTimes(1);
    } finally {
      onlineManager.setOnline(true);
    }
  });

  it("does not keep placeholder data of another key: a temporary failure there replaces it", () => {
    renderBlock(failedQuery("err-temporarily-unavailable", { data: overviewReference, isPlaceholderData: true }));
    expect(screen.getByRole("alert").textContent).toBe("Временно недоступно");
    expect(screen.queryByRole("button", { name: "Визиты" })).toBeNull();
  });

  it.each(["err-internal-error", "err-insufficient-role-primary-goal", "err-period-in-future", "err-filter-not-allowed", "err-project-deleting", "err-primary-goal-server"])("replaces the data with the failure for %s", (id) => {
    const renderReport = vi.fn(metricsOf);
    renderBlock(failedQuery(id, { data: overviewReference }), { render: renderReport });
    expect(renderReport).not.toHaveBeenCalled();
    expect(screen.queryByText("Не удалось обновить данные")).toBeNull();
  });
});
