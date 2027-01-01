// @vitest-environment jsdom
import { onlineManager, QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { secondaryButtonClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import { DataBlock, type DataBlockProps, type DataQuery } from "@/components/reports/data-block";
import { HOLD_TEXT, LifecycleGate } from "@/components/reports/lifecycle-gate";
import { ScreenPeriod } from "@/components/reports/screen-period";
import { createApiClient, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { CacheEpoch } from "@/lib/query/epoch";
import { portfolioStaleMarkerText } from "@/lib/reports/freshness";
import { createServices, ServicesContext, type AppServices } from "@/lib/services";
import { handleAccessLoss } from "@/lib/session/access-loss";
import type * as AccessLoss from "@/lib/session/access-loss";

import { allErrorCases, type ErrorCase } from "../../fixtures/dto/errors";
import { LIFECYCLE_ORG_ID, organizationDeleting, organizationOnHold, sessionWith } from "../../fixtures/dto/lifecycle";
import { portfolio } from "../../fixtures/dto/portfolio";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

/**
 * `DataBlock` is the shared-state frame of `ReportBlock` for any DTO
 * (stage-4-screens.md, «Общие состояния»): the portfolio here, diagnostics and
 * usage later. Every state is checked on `PortfolioReport`, which is not a
 * `ReportEnvelope`: no `errors[]`, a nullable watermark, no report timezone.
 */

vi.mock("@/lib/session/access-loss", async (importOriginal) => ({
  ...await importOriginal<typeof AccessLoss>(),
  handleAccessLoss: vi.fn(() => Promise.resolve()),
}));

afterEach(() => { cleanup(); vi.useRealTimers(); });

type PortfolioReport = components["schemas"]["PortfolioReport"];

const LOADING = { kind: "portfolio", label: "Загрузка портфеля" } as const;
const firstCase = portfolio.cases[0];
if (!firstCase) throw new Error("Missing portfolio fixture");
// The contract case is generated 9 min after its watermark (stale by the 120 s rule): the fresh one here lags 40 s.
const portfolioReport: PortfolioReport = {
  ...firstCase.response,
  generated_at: new Date(Date.parse(firstCase.response.freshness.processed_until ?? "") + 40_000).toISOString(),
};
const emptyPortfolio: PortfolioReport = { ...portfolioReport, projects: [] };
const STALE_TIMEZONE = "Etc/UTC";
const stalePortfolio: PortfolioReport = {
  ...portfolioReport,
  generated_at: new Date(Date.parse(portfolioReport.freshness.processed_until ?? "") + 10 * 60_000).toISOString(),
};
const firstProjectName = portfolioReport.projects[0]?.name ?? "";

const renderProjects = (report: PortfolioReport) => <ul aria-label="Проекты">{report.projects.map((project) => <li key={project.project_id}><DataText value={project.name} /></li>)}</ul>;
const staleText = (report: PortfolioReport) => portfolioStaleMarkerText(report, STALE_TIMEZONE);
const isEmpty = (report: PortfolioReport) => report.projects.length === 0;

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

function queryOf(state: Partial<DataQuery<PortfolioReport>>): DataQuery<PortfolioReport> {
  return { data: undefined, error: null, isError: false, isFetching: false, isPlaceholderData: false, errorUpdatedAt: 0, refetch: vi.fn(() => Promise.resolve()), ...state };
}

const failedQuery = (id: string, state: Partial<DataQuery<PortfolioReport>> = {}): DataQuery<PortfolioReport> =>
  queryOf({ isError: true, error: apiErrorOf(caseById(id)), errorUpdatedAt: Date.now(), ...state });

function PortfolioBlock({ query, ...props }: { readonly query: DataQuery<PortfolioReport> } & Partial<DataBlockProps<PortfolioReport>>) {
  return <section aria-label="Портфель"><DataBlock query={query} loading={LOADING} render={renderProjects} isEmpty={isEmpty} staleText={staleText} {...props} /></section>;
}

const renderBlock = (query: DataQuery<PortfolioReport>, props: Partial<DataBlockProps<PortfolioReport>> = {}) => render(<PortfolioBlock query={query} {...props} />);

const advance = async (milliseconds: number) => { await act(async () => { await vi.advanceTimersByTimeAsync(milliseconds); }); };
const advanceSeconds = async (seconds: number) => { for (let second = 0; second < seconds; second += 1) await advance(1_000); };

function withClient(client: QueryClient, children: ReactNode) {
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

describe("DataBlock: shared states on a DTO that is not a report", () => {
  it("Загрузка: a steady skeleton, never the data of another scope", async () => {
    const view = renderBlock(queryOf({}));
    expect(screen.getByRole("status", { name: "Загрузка портфеля" }).getAttribute("aria-busy")).toBe("true");
    expect(screen.queryByRole("list", { name: "Проекты" })).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("Обновляется: placeholder data of the previous scope is marked busy until its own answer", async () => {
    const view = renderBlock(queryOf({ data: portfolioReport, isPlaceholderData: true, isFetching: true }));
    expect(screen.getByRole("status", { name: "Обновляется" })).toBeTruthy();
    expect(screen.getByRole("list", { name: "Проекты" }).closest("[aria-busy]")?.getAttribute("aria-busy")).toBe("true");
    await expectNoAxeViolations(view.container);
  });

  it("Данные: the DTO is rendered with its meta, and a fresh answer has no marker", async () => {
    const view = renderBlock(queryOf({ data: portfolioReport }), { meta: (report) => <p>Период {report.period.from} — {report.period.to}</p> });
    expect(screen.getByText(firstProjectName)).toBeTruthy();
    expect(screen.getByText(`Период ${portfolioReport.period.from} — ${portfolioReport.period.to}`)).toBeTruthy();
    expect(screen.queryByText(/Данные устарели/)).toBeNull();
    expect(screen.queryByRole("status", { name: "Обновляется" })).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("Пусто: the block's own empty text replaces the data; meta stays", async () => {
    const renderReport = vi.fn(renderProjects);
    const view = renderBlock(queryOf({ data: emptyPortfolio }), { render: renderReport, empty: <p>В организации пока нет проектов.</p>, meta: () => <p>Мета</p> });
    expect(screen.getByText("В организации пока нет проектов.")).toBeTruthy();
    expect(screen.getByText("Мета")).toBeTruthy();
    expect(renderReport).not.toHaveBeenCalled();
    await expectNoAxeViolations(view.container);
  });

  it("Пусто без своего текста: «Нет данных за период.»; under filters «Нет результатов» with «Сбросить фильтры»", async () => {
    renderBlock(queryOf({ data: emptyPortfolio }));
    expect(screen.getByText("Нет данных за период.")).toBeTruthy();
    cleanup();
    const onResetFilters = vi.fn();
    const view = renderBlock(queryOf({ data: emptyPortfolio }), { filters: ["name:is:signup"], onResetFilters });
    expect(screen.getByText("Нет результатов")).toBeTruthy();
    const reset = screen.getByRole("button", { name: "Сбросить фильтры" });
    expect(reset.className.startsWith(secondaryButtonClass)).toBe(true);
    fireEvent.click(reset);
    expect(onResetFilters).toHaveBeenCalledTimes(1);
    await expectNoAxeViolations(view.container);
  });

  it("Устарело: the marker from `staleText` is shown with the data, not instead of it", async () => {
    const view = renderBlock(queryOf({ data: stalePortfolio }));
    const marker = portfolioStaleMarkerText(stalePortfolio, STALE_TIMEZONE);
    expect(marker).not.toBeNull();
    expect(screen.getByText(plain(marker ?? "missing marker"))).toBeTruthy();
    expect(screen.getByText(firstProjectName)).toBeTruthy();
    await expectNoAxeViolations(view.container);
  });

  it("Нет прав: 403 insufficient_role says «Недостаточно прав», never «Пусто»", async () => {
    const view = renderBlock(failedQuery("err-goal-insufficient-role"));
    expect(screen.getByText("Недостаточно прав")).toBeTruthy();
    expect(screen.queryByText("Нет данных за период.")).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("Не участник: 403 not_member of the portfolio hands over to the access-loss path and draws nothing", async () => {
    const services = createServices(vi.fn(), "https://app.test/api");
    const failure = apiErrorOf(caseById("err-not-member"));
    function NotMember() {
      const query = useQuery<PortfolioReport>({ queryKey: ["portfolio", "not-member"], queryFn: () => Promise.reject(failure), retry: false });
      return <div data-testid="block"><DataBlock query={query} loading={LOADING} render={renderProjects} isEmpty={isEmpty} />{query.isError ? <span>failed</span> : null}</div>;
    }
    render(withClient(services.queryClient, <NotMember />));
    await screen.findByText("failed");
    expect(handleAccessLoss).toHaveBeenCalledWith("not_member", expect.anything(), { fromOtherTab: false });
    expect(screen.getByTestId("block").textContent).toBe("failed");
    services.queryClient.clear();
  });

  it("Временная недоступность: 503 of the portfolio says «Временно недоступно» and repeats not before Retry-After", async () => {
    vi.useFakeTimers();
    const query = failedQuery("err-portfolio-unavailable");
    renderBlock(query);
    expect(screen.getByRole("alert").textContent).toBe("Временно недоступно");
    expect(screen.queryByText(firstProjectName)).toBeNull();
    expect(screen.getByRole("button", { name: "Повторить" }).hasAttribute("disabled")).toBe(true);
    await advance(999);
    expect(query.refetch).not.toHaveBeenCalled();
    await advance(1);
    expect(query.refetch).toHaveBeenCalledTimes(1);
  });

  it("Отчёты восстанавливаются: 503 reports_restoring says so and repeats after Retry-After", async () => {
    vi.useFakeTimers();
    const query = failedQuery("err-reports-restoring");
    renderBlock(query);
    expect(screen.getByRole("alert").textContent).toBe("Отчёты восстанавливаются после сбоя");
    await advance(29_999);
    expect(query.refetch).not.toHaveBeenCalled();
    await advance(1);
    expect(query.refetch).toHaveBeenCalledTimes(1);
  });

  it("Очередь отчётов: «Повторить» opens at Retry-After and nothing repeats by itself", async () => {
    vi.useFakeTimers();
    const query = failedQuery("err-rate-limited-org");
    renderBlock(query);
    expect(screen.getByRole("alert").textContent).toBe("Отчёты в очереди");
    const button = screen.getByRole("button", { name: "Повторить" });
    expect(button.hasAttribute("disabled")).toBe(true);
    await advanceSeconds(5);
    expect(query.refetch).not.toHaveBeenCalled();
    expect(button.hasAttribute("disabled")).toBe(false);
    fireEvent.click(button);
    expect(query.refetch).toHaveBeenCalledTimes(1);
  });

  it("Период недоступен: one «Показать за <период>», no retry", async () => {
    const onShowPeriod = vi.fn();
    const view = renderBlock(failedQuery("err-raw-not-retained-overview-filters"), { onShowPeriod });
    expect(screen.getByRole("status").textContent).toBe("Период недоступен");
    expect(screen.getAllByRole("button")).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Показать за 13\u00A0авг.\u00A0– 10\u00A0нояб.\u00A02026" }));
    expect(onShowPeriod).toHaveBeenCalledWith({ from: "2026-08-13", to: "2026-11-10", max_days: 90 });
    await expectNoAxeViolations(view.container);
  });

  it("Период недоступен inside ScreenPeriod: the screen explains it once, the block only says it has nothing", () => {
    render(<ScreenPeriod onShowPeriod={vi.fn()}><PortfolioBlock query={failedQuery("err-raw-not-retained-overview-filters")} /></ScreenPeriod>);
    expect(screen.getAllByRole("button", { name: "Показать за 13\u00A0авг.\u00A0– 10\u00A0нояб.\u00A02026" })).toHaveLength(1);
    expect(screen.getByText("Отчёт за выбранный период не построен.")).toBeTruthy();
  });

  it("Период ещё не начался: 422 period_in_future of the portfolio explains without retry", async () => {
    const view = renderBlock(failedQuery("err-portfolio-period-in-future"));
    expect(screen.getByRole("status").textContent).toBe("Период ещё не начался");
    expect(screen.queryByRole("button")).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("Ошибка сервера: 500 is a screen error, never the data it still holds", async () => {
    const renderReport = vi.fn(renderProjects);
    const query = failedQuery("err-internal-error", { data: portfolioReport });
    const view = renderBlock(query, { render: renderReport });
    expect(screen.getByRole("alert").textContent).toBe("Ошибка сервера");
    expect(renderReport).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Повторить" }));
    expect(query.refetch).toHaveBeenCalledTimes(1);
    await expectNoAxeViolations(view.container);
  });

  it("Офлайн без данных: «Не удалось загрузить данные.» with a retry instead of a skeleton or zero", () => {
    onlineManager.setOnline(false);
    try {
      renderBlock(queryOf({ isError: true, error: new TypeError("Failed to fetch"), errorUpdatedAt: Date.now() }));
      expect(screen.getByRole("alert").textContent).toBe("Не удалось загрузить данные.");
      expect(screen.getByRole("button", { name: "Повторить" })).toBeTruthy();
      expect(screen.queryByRole("status", { name: "Загрузка портфеля" })).toBeNull();
    } finally {
      onlineManager.setOnline(true);
    }
  });

  it("Офлайн с данными: the data stays under «Не удалось обновить данные»", () => {
    onlineManager.setOnline(false);
    try {
      renderBlock(queryOf({ data: portfolioReport, isError: true, error: new TypeError("Failed to fetch"), errorUpdatedAt: Date.now() - 1 }));
      expect(screen.getByRole("alert").textContent).toBe("Не удалось обновить данные");
      expect(screen.getByText(firstProjectName)).toBeTruthy();
    } finally {
      onlineManager.setOnline(true);
    }
  });

  it("a temporary failure of a background refetch keeps the data under a banner; a lasting one replaces it", () => {
    renderBlock(failedQuery("err-portfolio-unavailable", { data: portfolioReport }));
    expect(screen.getByRole("alert").textContent).toBe("Не удалось обновить данные");
    expect(screen.getByText(firstProjectName)).toBeTruthy();
    cleanup();
    renderBlock(failedQuery("err-portfolio-unavailable", { data: portfolioReport, isPlaceholderData: true }));
    expect(screen.getByRole("alert").textContent).toBe("Временно недоступно");
    expect(screen.queryByText(firstProjectName)).toBeNull();
  });

  it("the failure stays on screen while the same query is repeated: no skeleton in between", () => {
    const errorUpdatedAt = Date.now();
    const view = renderBlock(failedQuery("err-internal-error", { errorUpdatedAt }));
    expect(screen.getByRole("alert").textContent).toBe("Ошибка сервера");
    view.rerender(<PortfolioBlock query={queryOf({ isFetching: true, errorUpdatedAt })} />);
    expect(screen.getByRole("alert").textContent).toBe("Ошибка сервера");
    expect(screen.queryByRole("status", { name: "Загрузка портфеля" })).toBeNull();
  });

  it("a footer is drawn under the data only for a successful answer", () => {
    renderBlock(queryOf({ data: portfolioReport }), { footer: () => <p>Подвал</p> });
    expect(screen.getByText("Подвал")).toBeTruthy();
    cleanup();
    renderBlock(failedQuery("err-internal-error"), { footer: () => <p>Подвал</p> });
    expect(screen.queryByText("Подвал")).toBeNull();
  });
});

describe("DataBlock inside an organization's LifecycleGate", () => {
  function servicesFor(session: components["schemas"]["CurrentSession"]): AppServices {
    const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
    const fetchImpl = (request: Request) => Promise.resolve(new URL(request.url).pathname === "/api/session" ? json(200, session) : json(404, { code: "not_found", message: "Нет такого пути." }));
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    return { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  }

  function renderGated(session: components["schemas"]["CurrentSession"]) {
    const services = servicesFor(session);
    const failure = apiErrorOf(caseById("err-organization-deleting"));
    function Portfolio() {
      const query = useQuery<PortfolioReport>({ queryKey: ["org", LIFECYCLE_ORG_ID, "portfolio"], queryFn: () => Promise.reject(failure) });
      return <DataBlock query={query} loading={LOADING} render={renderProjects} isEmpty={isEmpty} />;
    }
    return render(<ServicesContext value={services}><QueryClientProvider client={services.queryClient}><main>
      <LifecycleGate organizationId={LIFECYCLE_ORG_ID} projectId={null}><Portfolio /></LifecycleGate>
    </main></QueryClientProvider></ServicesContext>);
  }

  it("Удаление: a 409 of the organization closes the screen with «Организация удаляется»", async () => {
    const view = renderGated(sessionWith(organizationDeleting));
    expect((await screen.findByRole("heading", { name: "Организация удаляется" })).textContent).toBe("Организация удаляется");
    expect(screen.queryByText("Отчёт сейчас недоступен")).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("Удержание: the same 409 under registry hold says so, without a word about deletion", async () => {
    const view = renderGated(sessionWith(organizationOnHold));
    expect((await screen.findByText(`${HOLD_TEXT.organization}.`)).getAttribute("role")).toBe("status");
    await waitFor(() => expect(view.container.textContent).not.toMatch(/удал/i));
  });
});
