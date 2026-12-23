// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { PortfolioScreen } from "@/app/o/[org]/projects/portfolio-screen";
import { valueLabel } from "@/components/reports/metric";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import { DEFAULT_REPORT_STATE, type ReportState } from "@/lib/url/report-state";

import { errors } from "../../fixtures/dto/errors";
import { nineProjects } from "../../fixtures/dto/portfolio-many";
import { HOSTILE_PROJECT_NAME, closedWeek, everyCollectionStatus } from "../../fixtures/dto/portfolio-states";
import { PRESET_NOW, losAngelesPreviousDay, tokyoAndLosAngeles } from "../../fixtures/dto/portfolio-timezones";
import { expectNoAxeViolations } from "./support/axe";

/**
 * Every state of the portfolio screen (4-02 S4) on DTO fixtures, through the
 * real hook and `DataBlock`: the browser is in Europe/Kyiv at
 * 2026-11-11T23:30:00Z, the closed week is 2026-11-01 — 2026-11-07.
 */

const ORGANIZATION_ID = "org_01j3tw4000e00800000000005h";
const WEEK: ReportState = { ...DEFAULT_REPORT_STATE, period: { kind: "custom", from: "2026-11-01", to: "2026-11-07" }, compare: "previous_period" };
const TODAY: ReportState = { ...DEFAULT_REPORT_STATE, period: { kind: "preset", preset: "today" } };

const urlState = vi.hoisted(() => ({ current: null as ReportState | null }));
vi.mock("@/lib/url/use-report-state", () => ({
  useReportState: () => {
    if (urlState.current === null) throw new Error("The test sets the URL state first");
    return { state: urlState.current, update: vi.fn() };
  },
}));

type Answer = { readonly status: number; readonly body: unknown; readonly headers?: Readonly<Record<string, string>> };

const ok = (body: unknown): Answer => ({ status: 200, body });
function errorCase(id: string): Answer {
  const found = errors.cases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`${id} is missing from errors.json`);
  return { status: found.status, body: found.response, headers: found.headers };
}

function renderScreen(state: ReportState, answer: (from: string | null) => Answer | null) {
  const requests: URL[] = [];
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = {
    api: createApiClient((request) => {
      const url = new URL(request.url);
      requests.push(url);
      const chosen = answer(url.searchParams.get("from"));
      // null: the answer never comes, as a request still in flight.
      if (chosen === null) return new Promise<Response>(() => undefined);
      return Promise.resolve(new Response(JSON.stringify(chosen.body), { status: chosen.status, headers: { "Content-Type": "application/json", ...chosen.headers } }));
    }, "https://app.test/api"),
    queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn(),
  };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  urlState.current = state;
  const view = render(<PortfolioScreen organizationId={ORGANIZATION_ID} />, { wrapper });
  return { requests, view };
}

const rowOf = (name: RegExp) => {
  const row = screen.getByRole("rowheader", { name }).closest("tr");
  if (row === null) throw new Error(`No row for ${String(name)}`);
  return within(row);
};
/** The project names in table order; the total row is «Итого». */
const rowNames = () => screen.getAllByRole("rowheader").map((header) => header.querySelector("a")?.textContent ?? "Итого");

beforeEach(() => {
  vi.stubEnv("TZ", "Europe/Kyiv");
  vi.useFakeTimers({ now: Date.parse(PRESET_NOW), toFake: ["Date"] });
});
afterEach(() => { cleanup(); vi.useRealTimers(); vi.unstubAllEnvs(); });

describe("portfolio table", () => {
  it("loading: the skeleton, never a table of zeros", () => {
    renderScreen(WEEK, () => null);
    expect(screen.getByRole("status", { name: "Загрузка проектов" })).toBeTruthy();
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("an organization without projects says what to do next, not just «нет проектов»", async () => {
    renderScreen(WEEK, (from) => from === null ? ok({ items: [{ id: ORGANIZATION_ID, role: "owner" }] }) : ok({ ...closedWeek, projects: [] }));
    expect(await screen.findByRole("heading", { name: "Создайте первый проект" })).toBeTruthy();
    expect(await screen.findByRole("link", { name: "Создать проект" })).toBeTruthy();
    expect(screen.queryByRole("group", { name: "Период" })).toBeNull();
    expect(screen.queryByText(/Данные устарели/u)).toBeNull();
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("every collection status in its own words: a delay is not an absence of events", async () => {
    const { view } = renderScreen(WEEK, () => ok(everyCollectionStatus));
    await screen.findByRole("table");
    expect(rowOf(/^Блог Metrilark/).getByText("Данные поступают")).toBeTruthy();
    expect(rowOf(/^Интернет-магазин/).getByText("Обработка задержана")).toBeTruthy();
    expect(rowOf(/^Документация/).getByText("Нет недавних событий")).toBeTruthy();
    expect(rowOf(/^Новый сайт/).getAllByText("Событий ещё не было")).toHaveLength(2);
    expect(rowOf(/<img/).getByText("Проверка сейчас недоступна")).toBeTruthy();
    await expectNoAxeViolations(view.container);
  });

  it("a hostile project name is shown literally and creates no markup", async () => {
    renderScreen(WEEK, () => ok(everyCollectionStatus));
    await screen.findByRole("table");
    const link = screen.getByRole("link", { name: HOSTILE_PROJECT_NAME });
    expect(link.textContent).toBe(HOSTILE_PROJECT_NAME);
    expect(screen.getByRole("table").querySelector("img, script, iframe, [onerror], [onload]")).toBeNull();
  });

  it("a project without a primary goal says «Не задана»; one with a goal shows the rate with its numerator and denominator", async () => {
    renderScreen(WEEK, () => ok(closedWeek));
    await screen.findByRole("table");
    expect(rowOf(/^Документация/).getByText("Не задана")).toBeTruthy();
    expect(rowOf(/^Блог Metrilark/).getByText(/^64 из 3\s120 посетителей по дням$/)).toBeTruthy();
  });

  it("a gap marks the project and the total: «Часть данных недоступна»", async () => {
    renderScreen(WEEK, () => ok(closedWeek));
    await screen.findByRole("table");
    expect(rowOf(/^Лендинг/).getByText("Часть данных недоступна")).toBeTruthy();
    expect(rowOf(/^Итого по проектам/).getByText("Часть данных недоступна")).toBeTruthy();
    expect(rowOf(/^Блог Metrilark/).queryByText("Часть данных недоступна")).toBeNull();
  });

  it("the total sums visitor-days, says they are not people, and the closed week is complete", async () => {
    renderScreen(WEEK, () => ok({ ...closedWeek, generated_at: closedWeek.freshness.processed_until ?? closedWeek.generated_at }));
    await screen.findByRole("table");
    const total = rowOf(/^Итого по проектам/);
    expect(total.getByText("Сумма посетителей по дням по проектам — не уникальные люди")).toBeTruthy();
    expect(total.getByText("Каждый проект — за эти даты по своему времени")).toBeTruthy();
    expect(total.queryByText("Итог неполный")).toBeNull();
    expect(screen.queryByText(/^Данные устарели/)).toBeNull();
  });

  it("stale: the earliest project's watermark is over 120 s behind the answer", async () => {
    renderScreen(WEEK, () => ok(closedWeek));
    expect(await screen.findByText(/^Данные устарели · обработано до 11 нояб\. 2026, 11:51$/)).toBeTruthy();
  });

  it("a project whose day has not started says so instead of zeros, and the total is incomplete", async () => {
    renderScreen(TODAY, () => ok(tokyoAndLosAngeles));
    await screen.findByRole("table");
    const losAngeles = rowOf(/^Лос-Анджелес: блог/);
    expect(losAngeles.getByText("Сутки проекта ещё не начались")).toBeTruthy();
    expect(losAngeles.queryByText("0")).toBeNull();
    expect(rowOf(/^Итого по проектам/).getByText("Итог неполный")).toBeTruthy();
  });

  it("period_in_future of a preset: the previous day with an explanation, no error", async () => {
    const { requests } = renderScreen(TODAY, (from) => from === "2026-11-12" ? errorCase("err-portfolio-period-in-future") : ok(losAngelesPreviousDay));
    expect(await screen.findByText("У ваших проектов этот день ещё не начался. Показаны предыдущие сутки: 11 нояб. 2026")).toBeTruthy();
    expect(requests).toHaveLength(2);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("search by name or domain, and «Ничего не найдено» when nothing matches", async () => {
    renderScreen(WEEK, () => ok(closedWeek));
    await screen.findByRole("table");
    fireEvent.change(screen.getByLabelText("Поиск проекта"), { target: { value: "DOCS.EXAMPLE" } });
    expect(rowNames()).toEqual(["Документация", "Итого"]);
    fireEvent.change(screen.getByLabelText("Поиск проекта"), { target: { value: "нет-такого-проекта" } });
    expect(screen.getByText("Ничего не найдено. Измените название или очистите поиск.")).toBeTruthy();
    expect(screen.getByRole("status", { name: "" }).textContent).toBe("Показано проектов: 0");
  });

  it("a search narrows the rows, not the total: the total row then says it is over all projects", async () => {
    renderScreen(WEEK, () => ok(closedWeek));
    await screen.findByRole("table");
    const totalHeader = () => screen.getAllByRole("rowheader").at(-1);
    const pageviews = () => totalHeader()?.closest("tr")?.querySelector('td[data-label="Просмотры"]')?.textContent;
    const allPageviews = pageviews();
    expect(totalHeader()?.textContent).toMatch(/^Итого по проектам/);
    fireEvent.change(screen.getByLabelText("Поиск проекта"), { target: { value: "DOCS.EXAMPLE" } });
    expect(rowNames()).toEqual(["Документация", "Итого"]);
    expect(totalHeader()?.textContent).toMatch(/^Итого по всем проектам/);
    expect(pageviews()).toBe(allPageviews);
    fireEvent.change(screen.getByLabelText("Поиск проекта"), { target: { value: "" } });
    expect(totalHeader()?.textContent).toMatch(/^Итого по проектам/);
  });

  it("sorts by name, pageviews, events, change and the last event, and marks the sorted column", async () => {
    renderScreen(WEEK, () => ok(closedWeek));
    await screen.findByRole("table");
    const order = (value: string) => { fireEvent.change(screen.getByLabelText("Порядок"), { target: { value } }); return rowNames().slice(0, -1); };
    const sorted = () => screen.getAllByRole("columnheader").filter((header) => header.hasAttribute("aria-sort")).map((header) => [header.textContent, header.getAttribute("aria-sort")]);
    expect(order("name")).toEqual(["Блог Metrilark", "Документация", "Интернет-магазин «Северный ветер» — очень длинное название проекта для проверки переноса строк", "Лендинг"]);
    expect(sorted()).toEqual([["Проект", "ascending"]]);
    expect(order("pageviews").map((name) => name?.slice(0, 12))).toEqual(["Интернет-маг", "Блог Metrila", "Документация", "Лендинг"]);
    expect(sorted()).toEqual([["Просмотры", "descending"]]);
    expect(order("events").map((name) => name?.slice(0, 12))).toEqual(["Интернет-маг", "Блог Metrila", "Лендинг", "Документация"]);
    // Docs grew 5 000 %, the blog 6 %, the shop −4 %, the landing −14 %.
    expect(order("change").map((name) => name?.slice(0, 12))).toEqual(["Документация", "Блог Metrila", "Интернет-маг", "Лендинг"]);
    expect(sorted()).toEqual([["Изменение просмотров", "descending"]]);
    expect(order("last_event").map((name) => name?.slice(0, 12))).toEqual(["Интернет-маг", "Блог Metrila", "Лендинг", "Документация"]);
    expect(sorted()).toEqual([["Последнее событие", "descending"]]);
  });

  it("nine projects: every one is a row, the total is the sum of all nine and stays last in any order (QA 4-02)", async () => {
    renderScreen(WEEK, () => ok(nineProjects));
    await screen.findByRole("table");
    expect(screen.getByRole("status", { name: "" }).textContent).toBe("Показано проектов: 9");
    expect(rowNames()).toHaveLength(10);
    // 7 410 + 40 210 + 1 530 + 260 of the four, then 14 820 + 4 590 + 520 + 80 420 + 22 230 of the five copies.
    const totalCell = (label: string) => screen.getByRole("rowheader", { name: /^Итого по проектам/ }).closest("tr")?.querySelector(`td[data-label="${label}"]`)?.textContent;
    expect(totalCell("Просмотры")).toBe(valueLabel(171_990));
    expect(totalCell("События")).toBe(valueLabel(32_730));
    expect(totalCell("Посетители по дням")).toBe(valueLabel(60_430));
    const order = (value: string) => { fireEvent.change(screen.getByLabelText("Порядок"), { target: { value } }); return rowNames(); };
    expect(order("pageviews").map((name) => name?.slice(0, 8))).toEqual(["Оптовый ", "Интернет", "Форум", "Академия", "Блог Met", "Вакансии", "Документ", "Журнал", "Лендинг", "Итого"]);
    expect(order("name").map((name) => name?.slice(0, 8))).toEqual(["Академия", "Блог Met", "Вакансии", "Документ", "Журнал", "Интернет", "Лендинг", "Оптовый ", "Форум", "Итого"]);
    expect(order("events").at(-1)).toBe("Итого");
    fireEvent.change(screen.getByLabelText("Поиск проекта"), { target: { value: "example.com" } });
    // Search keeps the chosen order (events) and the total last.
    expect(rowNames()).toEqual(["Оптовый магазин", "Академия", "Блог Metrilark", "Вакансии", "Итого"]);
  });

  it("without a comparison there is no change column and no order by change", async () => {
    renderScreen({ ...WEEK, compare: "none" }, () => ok(closedWeek));
    await screen.findByRole("table");
    expect(screen.queryByRole("columnheader", { name: "Изменение просмотров" })).toBeNull();
    expect(within(screen.getByLabelText("Порядок")).queryByRole("option", { name: "По изменению просмотров" })).toBeNull();
  });

  it("the project link carries the portfolio period", async () => {
    renderScreen(WEEK, () => ok(closedWeek));
    await screen.findByRole("table");
    expect(screen.getByRole("link", { name: "Блог Metrilark" }).getAttribute("href"))
      .toBe(`/o/${ORGANIZATION_ID}/p/prj_01j3tw4000e008000000000051/overview?from=2026-11-01&to=2026-11-07&compare=previous_period`);
  });
});

describe("portfolio shared states through DataBlock", () => {
  it.each([
    ["insufficient role", errorCase("err-goal-insufficient-role"), "Недостаточно прав"],
    ["temporarily unavailable", { status: 503, body: { code: "temporarily_unavailable", message: "Недоступно." }, headers: { "Retry-After": "60" } }, "Временно недоступно"],
    // Over 30 s: no hidden automatic repeat, the queue is shown at once.
    ["the organization's report queue", { ...errorCase("err-rate-limited-org"), headers: { "Retry-After": "60" } }, "Отчёты в очереди"],
    ["server error", errorCase("err-internal-error"), "Ошибка сервера"],
  ] as const)("%s: the failure stays on screen instead of data", async (_name, answer, title) => {
    renderScreen(WEEK, () => answer);
    expect(await screen.findByText(title)).toBeTruthy();
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("not a member: the shell takes over, the block shows neither data nor its own panel", async () => {
    const { requests } = renderScreen(WEEK, () => errorCase("err-not-member"));
    await vi.waitFor(() => expect(requests).toHaveLength(1));
    await vi.waitFor(() => expect(screen.queryByRole("status", { name: "Загрузка проектов" })).toBeNull());
    expect(screen.queryByRole("table")).toBeNull();
    expect(screen.queryByText("Нет доступа к этой организации.")).toBeNull();
  });
});
