// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { OverviewScreen } from "@/app/o/[org]/p/[project]/overview/overview-screen";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import type { Report } from "@/lib/reports/types";
import type { ReportState } from "@/lib/url/report-state";
import { ServicesContext, type AppServices } from "@/lib/services";
import type * as Queries from "@/lib/queries";

import { breakdownByDimension } from "../../fixtures/dto/breakdown-dimensions";
import { breakdownReference } from "../../fixtures/dto/breakdown-reference";
import { dimensionList } from "../../fixtures/dto/dimensions";
import { goalsReport, goalsReportEmpty } from "../../fixtures/dto/goals-report-empty";
import { breakdownZero } from "../../fixtures/dto/breakdown-reference";
import { overviewReference, overviewZero } from "../../fixtures/dto/overview-reference";
import { partial_error } from "../../fixtures/dto/partial-error";
import { MOCK_ORG_ID, mockProjectsByOrg } from "../../fixtures/dto/session";
import { timeseriesZero, timeseriesZeroBaseline } from "../../fixtures/dto/timeseries-reference";

/**
 * The assembled overview (4-01 S10): every block is its own report state, a
 * failed or partial block hides nothing else, zero comes only from a successful
 * answer, a new project hides the previous one's data at once, and a card asks
 * only for its active tab (D14).
 */

vi.mock("@/components/shell/context-bar", () => ({ ContextBar: () => null }));
const BASE_STATE = { environment: "production", period: { kind: "custom", from: "2026-11-01", to: "2026-11-07" }, compare: "previous_period", filters: [], metric: "pageviews", interval: "day", goal: null } as const;
const url = vi.hoisted((): { update: (...args: unknown[]) => void; goal: string | null } => ({ update: () => undefined, goal: null }));
vi.mock("@/lib/url/use-report-state", () => ({ useReportState: () => ({ state: { ...BASE_STATE, goal: url.goal }, update: url.update }) }));
vi.mock("@/lib/queries", async () => {
  const actual = await vi.importActual<typeof Queries>("@/lib/queries");
  const { mockProjectsByOrg: projects, MOCK_ORG_ID: org } = await import("../../fixtures/dto/session");
  return { ...actual, useProjects: () => ({ data: projects[org], isSuccess: true }) };
});
afterEach(() => { cleanup(); url.update = () => undefined; url.goal = null; });

const [PROJECT_A, PROJECT_B] = mockProjectsByOrg[MOCK_ORG_ID]?.items ?? [];
if (!PROJECT_A || !PROJECT_B) throw new Error("Two shared projects are needed");

type Plain = { readonly status: number; readonly body: unknown; readonly headers?: Readonly<Record<string, string>> };
type Answer = Plain | "pending" | Promise<Plain>;
type Route = "overview" | "timeseries" | "goals" | "dimensions" | "range-estimate" | `breakdown/${string}`;

const ok = (body: unknown): Answer => ({ status: 200, body });
const breakdownOf = (dimension: string): Report => (dimension === "path" ? breakdownReference : breakdownByDimension.get(dimension) ?? breakdownReference);

function routeOf(url: URL): { readonly projectId: string; readonly route: Route } {
  const match = /\/projects\/([^/]+)\/(reports\/)?(.+)$/.exec(url.pathname);
  return { projectId: match?.[1] ?? "", route: (match?.[3] ?? "") as Route };
}

function setup(answer: (route: Route, projectId: string) => Answer | undefined) {
  const requests: Route[] = [];
  const urls: URL[] = [];
  const fetchImpl = (request: Request): Promise<Response> => {
    const { projectId, route } = routeOf(new URL(request.url));
    requests.push(route);
    urls.push(new URL(request.url));
    const chosen = answer(route, projectId) ?? (route === "overview" ? ok(overviewReference) : route === "timeseries" ? ok(timeseriesZeroBaseline)
      : route === "goals" ? ok(goalsReport)
      : route === "dimensions" ? ok(dimensionList) : ok(breakdownOf(route.replace("breakdown/", ""))));
    if (chosen === "pending") return new Promise(() => undefined);
    const respond = (plain: Plain) => new Response(JSON.stringify(plain.body), { status: plain.status, headers: { "Content-Type": "application/json", ...plain.headers } });
    return chosen instanceof Promise ? chosen.then(respond) : Promise.resolve(respond(chosen));
  };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  const view = render(<OverviewScreen organizationId={MOCK_ORG_ID} projectId={PROJECT_A?.id ?? ""} />, { wrapper });
  return { requests, urls, view };
}

const region = (name: string) => screen.getByRole("region", { name });
const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });

describe("OverviewScreen", () => {
  it("asks for the overview, the series, the goals and the active tab of each card: six reports (D14, 4-02 S10)", async () => {
    const { requests } = setup(() => undefined);
    await waitFor(() => expect(within(region("Устройства")).getByRole("table")).toBeTruthy());
    expect(requests.filter((route) => route !== "dimensions").toSorted()).toEqual(["breakdown/device_type", "breakdown/path", "breakdown/referrer_source", "goals", "overview", "timeseries"]);

    fireEvent.click(within(region("Устройства")).getByRole("tab", { name: "Браузеры" }));
    await waitFor(() => expect(requests).toContain("breakdown/browser"));
    expect(requests.filter((route) => route.startsWith("breakdown/"))).toHaveLength(4);
    expect(within(region("Устройства")).getByRole("tab", { name: "Браузеры" }).getAttribute("aria-selected")).toBe("true");
  });

  it("with data the zone is named once, by the meta line of the metrics, and the screen adds no line of its own", async () => {
    setup(() => undefined);
    await waitFor(() => expect(within(region("Показатели")).getByRole("button", { name: "Визиты" })).toBeTruthy());
    // The watermark sits in two spans (short on a phone, whole from sm up), so the line is matched as a whole.
    const metaLine = new RegExp(`^${overviewReference.period.timezone} · Период .* · данные до `);
    expect(screen.getAllByText((_, element) => element?.tagName === "P" && metaLine.test(element.textContent ?? ""))).toHaveLength(1);
    expect(screen.queryByText(/Часовой пояс/)).toBeNull();
  });

  it("a failed block shows its own error and every other block keeps its data", async () => {
    setup((route) => (route === "overview" ? { status: 500, body: { code: "internal_error", message: "Ошибка." } } : undefined));
    await waitFor(() => expect(within(region("Показатели")).getByRole("alert").textContent).toBe("Ошибка сервера"));
    await waitFor(() => expect(within(region("Динамика")).getAllByRole("table")).toHaveLength(1));
    expect(within(region("Страницы")).getByRole("table")).toBeTruthy();
    expect(within(region("Показатели")).queryByRole("button", { name: "Просмотры" })).toBeNull();
  });

  it("every block failing the same way gives one error and one «Повторить» for the screen, and the blocks are hidden under it until a retry brings them back", async () => {
    let isFailing = true;
    const { requests } = setup((route) => (route === "dimensions" || !isFailing ? undefined : { status: 500, body: { code: "internal_error", message: "Ошибка." } }));
    await waitFor(() => expect(screen.getAllByRole("alert")).toHaveLength(1));
    await settle();
    expect(screen.getAllByRole("alert")).toHaveLength(1);
    expect(screen.getByRole("alert").textContent).toBe("Ошибка сервера");
    expect(screen.getAllByRole("button", { name: "Повторить" })).toHaveLength(1);
    // No meta line is in sight under the one message, so the message names the zone itself.
    expect(screen.getAllByText(`Часовой пояс: ${PROJECT_A.timezone}`)).toHaveLength(1);
    // The blocks stay mounted (their queries keep running) but out of sight: no six «Отчёт не загружен» under the one message.
    const metrics = region("Показатели");
    expect(metrics.closest(".hidden")).not.toBeNull();
    expect(region("Страницы").closest(".hidden")).not.toBeNull();
    const before = requests.length;
    isFailing = false;
    fireEvent.click(screen.getByRole("button", { name: "Повторить" }));
    await waitFor(() => expect(requests.length).toBe(before + 6));
    await waitFor(() => expect(screen.queryAllByRole("alert")).toHaveLength(0));
    // The same section element: nothing remounted.
    expect(region("Показатели")).toBe(metrics);
    expect(metrics.closest(".hidden")).toBeNull();
    await waitFor(() => expect(within(region("Страницы")).getByRole("table")).toBeTruthy());
  });

  it("while one block is still loading, the blocks that already failed raise no alert of their own", async () => {
    setup((route) => (route === "dimensions" ? undefined : route === "goals" ? "pending" : { status: 500, body: { code: "internal_error", message: "Ошибка." } }));
    await settle();
    await settle();
    expect(screen.queryAllByRole("alert")).toHaveLength(0);
    expect(screen.queryByText("Отчёт не загружен: причина указана выше.")).toBeNull();
    expect(screen.queryAllByRole("button", { name: "Повторить" })).toHaveLength(0);
  });

  describe("failures that arrive one after another (FAILURE_HOLD_MS)", () => {
    const serverError: Answer = { status: 500, body: { code: "internal_error", message: "Ошибка." } };
    const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    afterEach(() => { vi.useRealTimers(); });

    it("holds the failed blocks as skeletons for 3 s while one block loads, then shows their own errors; the late block keeps its data", async () => {
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"], shouldAdvanceTime: true });
      let answerGoals: (answer: Plain) => void = () => undefined;
      const goals = new Promise<Plain>((resolve) => { answerGoals = resolve; });
      setup((route) => (route === "dimensions" ? undefined : route === "goals" ? goals : serverError));
      await advance(200);
      expect(screen.queryAllByRole("alert")).toHaveLength(0);
      await advance(2500);
      expect(screen.queryAllByRole("alert")).toHaveLength(0);
      await advance(600);
      expect(screen.getAllByRole("alert")).toHaveLength(5);
      expect(screen.getAllByRole("button", { name: "Повторить" })).toHaveLength(5);
      await act(async () => { answerGoals({ status: 200, body: goalsReport }); await vi.advanceTimersByTimeAsync(100); });
      expect(within(region("Цели")).getByText("Регистрация")).toBeTruthy();
      expect(screen.getAllByRole("alert")).toHaveLength(5);
    });

    it("six failures within the hold give the one page-level alert, never six", async () => {
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"], shouldAdvanceTime: true });
      let failGoals: (answer: Plain) => void = () => undefined;
      const goals = new Promise<Plain>((resolve) => { failGoals = resolve; });
      setup((route) => (route === "dimensions" ? undefined : route === "goals" ? goals : serverError));
      await advance(1000);
      expect(screen.queryAllByRole("alert")).toHaveLength(0);
      await act(async () => { failGoals({ status: 500, body: { code: "internal_error", message: "Ошибка." } }); await vi.advanceTimersByTimeAsync(100); });
      expect(screen.getAllByRole("alert")).toHaveLength(1);
      await advance(4000);
      expect(screen.getAllByRole("alert")).toHaveLength(1);
    });

    it("a retry starts the hold over for the retried block only, the other failed blocks keep their alerts", async () => {
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"], shouldAdvanceTime: true });
      setup((route) => (route === "dimensions" ? undefined : route === "goals" ? "pending" : serverError));
      await advance(3300);
      expect(screen.getAllByRole("alert")).toHaveLength(5);
      fireEvent.click(screen.getAllByRole("button", { name: "Повторить" })[0] as HTMLElement);
      await advance(200);
      expect(screen.getAllByRole("alert")).toHaveLength(4);
      expect(screen.getAllByRole("button", { name: "Повторить" })).toHaveLength(4);
      await advance(3300);
      expect(screen.getAllByRole("alert")).toHaveLength(5);
    });
  });

  it("a block failing alone keeps its own error even when the others failed differently", async () => {
    setup((route) => (route === "overview" ? { status: 500, body: { code: "internal_error", message: "Ошибка." } }
      : route === "timeseries" ? { status: 503, body: { code: "temporarily_unavailable", message: "Недоступно." }, headers: { "Retry-After": "60" } } : undefined));
    await waitFor(() => expect(within(region("Показатели")).getByRole("alert").textContent).toBe("Ошибка сервера"));
    await waitFor(() => expect(within(region("Динамика")).getByRole("alert").textContent).toBe("Временно недоступно"));
  });

  it("no events in any block gives one empty state with the way on, not «Нет данных за период.» in every block", async () => {
    const update = vi.fn();
    url.update = update;
    setup((route) => (route === "overview" ? ok(overviewZero) : route === "timeseries" ? ok(timeseriesZero) : route.startsWith("breakdown/") ? ok(breakdownZero) : undefined));
    await waitFor(() => expect(screen.getAllByText("Нет данных за период")).toHaveLength(1));
    await settle();
    expect(screen.queryByText("Нет данных за период.")).toBeNull();
    // The period of «события не приходили» is in the project's zone, and the hidden meta lines do not name it.
    expect(screen.getAllByText(`Часовой пояс: ${PROJECT_A.timezone}`)).toHaveLength(1);
    const check = screen.getByRole("link", { name: "Проверить подключение" });
    expect(check.getAttribute("href")).toBe(`/o/${MOCK_ORG_ID}/p/${PROJECT_A.id}/integration`);
    // A neutral block like every other one, with a secondary button: no warning tint.
    const empty = screen.getByRole("region", { name: "Нет данных за период" });
    expect(empty.classList.contains("report-panel")).toBe(true);
    expect(empty.className).not.toMatch(/warning/);
    expect(check.className.split(/\s+/)).toEqual(expect.arrayContaining(["border-control-border", "bg-surface"]));
    // The period of the test is custom: there is no wider preset to offer.
    expect(screen.queryByRole("button", { name: /^Показать за / })).toBeNull();
    // The goals card is not «no events»: it stays on screen.
    expect(screen.getByRole("region", { name: "Цели" })).toBeTruthy();
  });

  it("one empty block among blocks with data keeps its own «Нет данных за период.»", async () => {
    setup((route) => (route === "breakdown/path" ? ok(breakdownZero) : undefined));
    await waitFor(() => expect(within(region("Страницы")).getByText("Нет данных за период.")).toBeTruthy());
    expect(screen.queryByText("Нет данных за период")).toBeNull();
  });

  it("a partial error of one block names only that block and leaves the rest of the report visible", async () => {
    const partial = partial_error.cases[0]?.response;
    if (!partial) throw new Error("Missing partial-error fixture");
    setup((route) => (route === "overview" ? ok(partial) : route === "breakdown/path" ? { status: 503, body: { code: "temporarily_unavailable", message: "Недоступно." }, headers: { "Retry-After": "60" } } : undefined));
    await waitFor(() => expect(within(region("Показатели")).getByText("Сравнение с прошлым периодом: данные временно недоступны.")).toBeTruthy());
    expect(within(region("Показатели")).getByRole("button", { name: "Визиты" })).toBeTruthy();
    await waitFor(() => expect(within(region("Страницы")).getByRole("alert").textContent).toBe("Временно недоступно"));
    expect(within(region("Источники")).getByRole("table")).toBeTruthy();
    expect(within(region("Динамика")).getByRole("table")).toBeTruthy();
  });

  it("zero is shown only for a successful zero answer, never for a failure", async () => {
    setup((route) => (route === "overview" ? ok(overviewZero) : route === "timeseries" ? { status: 503, body: { code: "temporarily_unavailable", message: "Недоступно." }, headers: { "Retry-After": "60" } } : undefined));
    await waitFor(() => expect(within(region("Показатели")).getByText("Нет данных за период.")).toBeTruthy());
    // The zone and freshness of the answer stay above «Пусто» (the range sits on the dates button).
    // The watermark sits in two spans (short on a phone, whole from sm up), so the line is matched as a whole.
    const metaLine = new RegExp(`^${overviewZero.period.timezone} · Период .* · данные до `);
    expect(within(region("Показатели")).getByText((_, element) => element?.tagName === "P" && metaLine.test(element.textContent ?? ""))).toBeTruthy();
    await waitFor(() => expect(within(region("Динамика")).getByRole("alert").textContent).toBe("Временно недоступно"));
    expect(within(region("Динамика")).queryByText("Нет данных за период.")).toBeNull();
    expect(within(region("Динамика")).queryByRole("table")).toBeNull();
  });

  it("a new project hides the previous project's data at once, before its own answers", async () => {
    const { view } = setup((_route, projectId) => (projectId === PROJECT_B?.id ? "pending" : undefined));
    await waitFor(() => expect(within(region("Показатели")).getByRole("button", { name: "Визиты" })).toBeTruthy());
    view.rerender(<OverviewScreen organizationId={MOCK_ORG_ID} projectId={PROJECT_B?.id ?? ""} />);
    await settle();
    expect(within(region("Показатели")).queryByRole("button", { name: "Визиты" })).toBeNull();
    expect(within(region("Показатели")).getByRole("status", { name: "Загрузка показателей" })).toBeTruthy();
    expect(within(region("Динамика")).queryByRole("table")).toBeNull();
    expect(within(region("Страницы")).queryByRole("table")).toBeNull();
  });

  it("switching the chart to hours asks the estimate first; a refusal offers the allowed period and keeps the interval", async () => {
    const update = vi.fn();
    url.update = update;
    const denied = { report: "timeseries", route: "raw", allowed: false, limit_reason: "range_too_large", allowed_period: { from: "2026-11-05", to: "2026-11-07", max_days: 3 } };
    const { urls } = setup((route) => (route === "range-estimate" ? ok(denied) : undefined));
    const chart = await waitFor(() => within(region("Динамика")).getByRole("button", { name: "По часам" }));
    fireEvent.click(chart);
    const offer = await waitFor(() => within(region("Динамика")).getByRole("button", { name: "Показать за 5–7\u00A0нояб.\u00A02026" }));
    const estimate = urls.find((item) => item.pathname.endsWith("/range-estimate"));
    expect(estimate?.searchParams.get("report")).toBe("timeseries");
    expect(estimate?.searchParams.get("interval")).toBe("hour");
    expect(update).not.toHaveBeenCalled();

    fireEvent.click(offer);
    expect(update).toHaveBeenCalledWith(expect.objectContaining({ interval: "hour", period: { kind: "custom", from: "2026-11-05", to: "2026-11-07" } }));
    expect(screen.getByRole("heading", { level: 1, name: "Обзор проекта" })).toBe(document.activeElement);
  });

  it("an allowed estimate puts the hour interval into the URL", async () => {
    const update = vi.fn();
    url.update = update;
    setup((route) => (route === "range-estimate" ? ok({ report: "timeseries", route: "raw", allowed: true }) : undefined));
    fireEvent.click(await waitFor(() => within(region("Динамика")).getByRole("button", { name: "По часам" })));
    await waitFor(() => expect(update).toHaveBeenCalledWith(expect.objectContaining({ interval: "hour" })));
  });
  describe("the goals card (4-02 S10)", () => {
    it("stands beside the report cards and keeps its data when the overview fails", async () => {
      setup((route) => (route === "overview" ? { status: 500, body: { code: "internal_error", message: "Ошибка." } } : undefined));
      await waitFor(() => expect(within(region("Цели")).getByRole("table", { name: "Цели за период" })).toBeTruthy());
      expect(within(region("Показатели")).getByRole("alert").textContent).toBe("Ошибка сервера");
    });

    it("fails on its own: every other block keeps its data", async () => {
      setup((route) => (route === "goals" ? { status: 503, body: { code: "temporarily_unavailable", message: "Недоступно." }, headers: { "Retry-After": "60" } } : undefined));
      await waitFor(() => expect(within(region("Цели")).getByRole("alert").textContent).toBe("Временно недоступно"));
      await waitFor(() => expect(within(region("Показатели")).getByRole("button", { name: "Визиты" })).toBeTruthy());
      expect(within(region("Источники")).getByRole("table")).toBeTruthy();
    });

    it("without goals says so and links to the goals with the screen's context", async () => {
      setup((route) => (route === "goals" ? ok(goalsReportEmpty) : undefined));
      await waitFor(() => expect(within(region("Цели")).getByText("В проекте пока нет целей.")).toBeTruthy());
      const href = within(region("Цели")).getByRole("link", { name: "Все цели" }).getAttribute("href") ?? "";
      expect(href.startsWith(`/o/${MOCK_ORG_ID}/p/${PROJECT_A.id}/goals?`)).toBe(true);
      expect(new URL(href, "https://app.test").searchParams.get("from")).toBe("2026-11-01");
    });

    it("a goal picked in the card goes into the URL", async () => {
      const update = vi.fn();
      url.update = update;
      setup(() => undefined);
      const table = await waitFor(() => within(region("Цели")).getByRole("table", { name: "Цели за период" }));
      const [pick] = within(table).getAllByRole("button");
      if (!pick) throw new Error("No goal to pick");
      fireEvent.click(pick);
      const [next] = update.mock.calls[0] as [ReportState];
      expect(next.goal).toMatch(/^goal_/);
    });

    it("an unknown goal in the URL is dropped once the project is known, the history entry replaced (R10)", async () => {
      const update = vi.fn();
      url.update = update;
      url.goal = "goal_01j3tw4000e008000000000063";
      setup((route) => (route === "overview" ? { status: 404, body: { code: "not_found", message: "Цель не найдена." } } : undefined));
      await waitFor(() => expect(update).toHaveBeenCalledWith(expect.objectContaining({ goal: null }), { history: "replace" }));
      expect(update).toHaveBeenCalledTimes(1);
    });
  });

  describe("a period the reports refuse (QA 4-01, MAJOR-2)", () => {
    const refused = (code: string, from: string, to: string, maxDays: number): Answer => ({
      status: 422, body: { code, message: "Период недоступен.", details: { allowed_period: { from, to, max_days: maxDays } } },
    });
    const isReport = (route: Route) => route !== "dimensions" && route !== "range-estimate";

    it("one panel and one «Показать за …» for the whole screen, however many blocks refuse the period", async () => {
      const update = vi.fn();
      url.update = update;
      setup((route) => (isReport(route) ? refused("raw_not_retained", "2026-11-03", "2026-11-07", 5) : undefined));
      await waitFor(() => expect(screen.getAllByRole("button", { name: /^Показать за / })).toHaveLength(1));
      await settle();
      expect(screen.getAllByRole("button", { name: /^Показать за / })).toHaveLength(1);
      expect(screen.getAllByText("Период недоступен")).toHaveLength(1);
      expect(screen.getAllByText(/Отчёт можно построить за/)).toHaveLength(1);
      // Every block still says it has no report, without repeating the explanation; nothing looks like zero.
      for (const name of ["Показатели", "Динамика", "Источники", "Страницы", "Устройства", "Цели"]) {
        expect(within(region(name)).getByText("Отчёт за выбранный период не построен.")).toBeTruthy();
        expect(within(region(name)).queryByText("Нет данных за период.")).toBeNull();
      }

      fireEvent.click(screen.getByRole("button", { name: "Показать за 3–7\u00A0нояб.\u00A02026" }));
      expect(update).toHaveBeenCalledWith(expect.objectContaining({ period: { kind: "custom", from: "2026-11-03", to: "2026-11-07" } }));
      expect(screen.getByRole("heading", { level: 1, name: "Обзор проекта" })).toBe(document.activeElement);
    });

    it("different allowed periods of the blocks give the one period every block allows", async () => {
      setup((route) => (route === "overview" ? refused("raw_not_retained", "2026-11-02", "2026-11-07", 6)
        : route === "timeseries" ? refused("range_too_large", "2026-11-01", "2026-11-05", 5) : undefined));
      const offer = await waitFor(() => screen.getByRole("button", { name: /^Показать за / }));
      await settle();
      expect(screen.getAllByRole("button", { name: /^Показать за / })).toEqual([offer]);
      expect(offer.textContent).toBe("Показать за 2–5\u00A0нояб.\u00A02026");
      // A block that answered keeps its data.
      expect(within(region("Страницы")).getByRole("table")).toBeTruthy();
    });

    it("without an allowed period the panel only explains, once", async () => {
      setup((route) => (isReport(route) ? { status: 422, body: { code: "history_not_retained", message: "Нет данных." } } : undefined));
      await waitFor(() => expect(screen.getAllByText("Период недоступен")).toHaveLength(1));
      await settle();
      expect(screen.getAllByText("Данные за этот период уже не хранятся.")).toHaveLength(1);
      expect(screen.queryByRole("button", { name: /^Показать за |^Повторить/ })).toBeNull();
    });
  });
});
