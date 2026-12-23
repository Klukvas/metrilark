// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import eventNamesInput from "@fixtures/dto/event-names.json";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { EventsScreen } from "@/app/o/[org]/p/[project]/events/events-screen";
import { HOLD_TEXT } from "@/components/reports/lifecycle-gate";
import { createApiClient } from "@/lib/api/client";
import { CacheEpoch } from "@/lib/query/epoch";
import { staleMarkerText } from "@/lib/reports/freshness";
import type { Report } from "@/lib/reports/types";
import { ServicesContext, type AppServices } from "@/lib/services";
import type { ReportState } from "@/lib/url/report-state";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { breakdown } from "../../fixtures/dto/breakdown";
import { dimensionList } from "../../fixtures/dto/dimensions";
import { allErrorCases } from "../../fixtures/dto/errors";
import { EVENT_NAME_IN_REGISTRY, EVENT_NAME_OUTSIDE_REGISTRY, eventBreakdown } from "../../fixtures/dto/event-breakdown";
import { browserEventGoal, goalList } from "../../fixtures/dto/goals-list";
import { LIFECYCLE_ORG_ID, LIFECYCLE_PROJECT_ID, projectDeleting, projectListWith, projectOnHold } from "../../fixtures/dto/lifecycle";
import { propertyKeyRegistry } from "../../fixtures/dto/property-keys";
import { mockProjectsByOrg, mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

/**
 * The events screen (4-02 S5): a breakdown by `name` in the shared report
 * states, the source of each name from `listEventNames`, the goals that count
 * it from `listGoals`, and the project's property keys in a panel that fails on
 * its own. No individual log: values of properties open only in the detailed
 * report of 4-01 (R8).
 */

const ORG = LIFECYCLE_ORG_ID;
const PROJECT = LIFECYCLE_PROJECT_ID;
const BASE_STATE: ReportState = {
  environment: "production", period: { kind: "custom", from: "2026-10-12", to: "2026-11-11" }, compare: "none", filters: [], metric: "pageviews", interval: "day", goal: null,
};

vi.mock("@/components/shell/context-bar", () => ({ ContextBar: () => null }));
const url = vi.hoisted((): { state: unknown; search: string; update: (...args: unknown[]) => void } => ({ state: null, search: "", update: () => undefined }));
vi.mock("@/lib/url/use-report-state", () => ({ useReportState: () => ({ state: url.state, search: url.search, update: url.update }) }));
afterEach(() => { cleanup(); url.state = BASE_STATE; url.search = ""; url.update = () => undefined; });
url.state = BASE_STATE;

type Answer = { readonly status: number; readonly body: unknown; readonly headers?: Readonly<Record<string, string>> } | "pending";
/** `projects`, `session`, `dimensions`, `event-names`, `goals`, `properties`, `range-estimate` or `breakdown/<dimension>`. */
type Route = string;

const ok = (body: unknown): Answer => ({ status: 200, body });
const eventNames = eventNamesInput.cases.find((item) => item.id === "event-names-top")?.response;

function errorOf(id: string, headers: Readonly<Record<string, string>> = {}): Answer {
  const found = allErrorCases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing error case ${id}`);
  return { status: found.status, body: found.response, headers: { ...found.headers, ...headers } };
}

function routeOf(target: URL): Route {
  const path = target.pathname.replace(/^\/api\/v1/, "");
  if (path === "/session") return "session";
  if (path.endsWith("/projects")) return "projects";
  return /\/projects\/[^/]+\/(?:reports\/)?(.+)$/.exec(path)?.[1] ?? path;
}

const DEFAULTS: Readonly<Record<string, Answer>> = {
  projects: ok(mockProjectsByOrg[ORG]), session: ok(mockSession), dimensions: ok(dimensionList), "event-names": ok(eventNames),
  goals: ok(goalList), properties: ok(propertyKeyRegistry), "range-estimate": ok({ report: "breakdown", route: "aggregates", allowed: true }),
  "breakdown/name": ok(eventBreakdown),
};

function setup(answer: (route: Route) => Answer | undefined = () => undefined) {
  const urls: URL[] = [];
  const fetchImpl = (request: Request): Promise<Response> => {
    const target = new URL(request.url);
    urls.push(target);
    const route = routeOf(target);
    const chosen = answer(route) ?? DEFAULTS[route] ?? { status: 404, body: { code: "not_found", message: "Нет такого пути." } };
    if (chosen === "pending") return new Promise(() => undefined);
    return Promise.resolve(new Response(JSON.stringify(chosen.body), { status: chosen.status, headers: { "Content-Type": "application/json", ...chosen.headers } }));
  };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}><main>{children}</main></QueryClientProvider></ServicesContext>;
  const view = render(<EventsScreen organizationId={ORG} projectId={PROJECT} />, { wrapper });
  const breakdownRequests = () => urls.filter((item) => routeOf(item) === "breakdown/name");
  return { urls, view, breakdownRequests };
}

const eventsRegion = () => screen.getByRole("region", { name: "Имена событий" });
const propertiesRegion = () => screen.getByRole("region", { name: "Свойства событий" });
const eventTable = async () => within(eventsRegion()).findByRole("table");
function rowOf(table: HTMLElement, label: string): HTMLElement {
  const row = within(table).getAllByRole("rowheader").find((cell) => (cell.textContent ?? "").startsWith(label))?.closest("tr");
  if (!row) throw new Error(`No row ${label}`);
  return row;
}
const lastCells = (row: HTMLElement) => within(row).getAllByRole("cell").slice(-2).map((cell) => cell.textContent);

describe("EventsScreen", () => {
  it("asks for the breakdown by name for the header's period and environment, 100 rows first", async () => {
    const { breakdownRequests } = setup();
    const table = await eventTable();
    const [request] = breakdownRequests();
    expect(request?.searchParams.get("from")).toBe("2026-10-12");
    expect(request?.searchParams.get("to")).toBe("2026-11-11");
    expect(request?.searchParams.get("environment")).toBe("production");
    expect(request?.searchParams.get("limit")).toBe("100");
    expect(within(table).getAllByRole("columnheader").slice(-2).map((cell) => cell.textContent)).toEqual(["Источник", "Связанные цели"]);
    expect(screen.getByRole("heading", { level: 1, name: "События" })).toBeTruthy();
  });

  it("the source is the registry's dominant class over 7 days; a name outside the registry has none", async () => {
    setup();
    const table = await eventTable();
    await waitFor(() => expect(lastCells(rowOf(table, EVENT_NAME_IN_REGISTRY))[0]).toBe("Браузер"));
    expect(within(eventsRegion()).getByText(/преобладающий за 7 дней/)).toBeTruthy();
    expect(lastCells(rowOf(table, "pageview"))[0]).toBe("Просмотр страницы");
    const outside = rowOf(table, EVENT_NAME_OUTSIDE_REGISTRY);
    expect(within(outside).getByRole("rowheader").textContent).toContain("нет в реестре");
    expect(lastCells(outside)[0]).toBe("—Источник не указан");
    expect(within(rowOf(table, "Остальные")).getByRole("rowheader").textContent).not.toContain("нет в реестре");
  });

  it("related goals are joined by match.name on the client; goal names are text", async () => {
    const hostile = { ...browserEventGoal, id: "goal_01j3tw4000e0080000000000h9", name: HOSTILE_STRINGS[0]?.value ?? "" };
    const { view } = setup((route) => (route === "goals" ? ok({ items: [...goalList.items, hostile] }) : undefined));
    const table = await eventTable();
    await waitFor(() => expect(lastCells(rowOf(table, EVENT_NAME_IN_REGISTRY))[1]).toContain(browserEventGoal.name));
    expect(lastCells(rowOf(table, EVENT_NAME_IN_REGISTRY))[1]).toContain(HOSTILE_STRINGS[0]?.visible ?? "missing");
    expect(lastCells(rowOf(table, EVENT_NAME_OUTSIDE_REGISTRY))[1]).toBe("—Целей нет");
    expect(view.container.querySelector(HOSTILE_MARKUP_SELECTOR)).toBeNull();
  });

  it("when the registry or the goals fail, nothing is claimed about a name and the table stays", async () => {
    setup((route) => (route === "event-names" ? errorOf("err-event-names-unavailable") : route === "goals" ? errorOf("err-goals-unavailable") : undefined));
    const table = await eventTable();
    await waitFor(() => expect(within(eventsRegion()).getByText("Источник событий сейчас недоступен.")).toBeTruthy());
    expect(within(eventsRegion()).getByText("Связанные цели сейчас недоступны.")).toBeTruthy();
    expect(within(table).queryByText("нет в реестре")).toBeNull();
    expect(lastCells(rowOf(table, EVENT_NAME_OUTSIDE_REGISTRY))).toEqual(["—Нет данных", "—Нет данных"]);
  });

  it("a click on a name adds the filter name:is:<name>", async () => {
    const update = vi.fn();
    url.update = update;
    setup();
    const table = await eventTable();
    fireEvent.click(within(table).getByRole("button", { name: EVENT_NAME_IN_REGISTRY }));
    expect(update).toHaveBeenCalledWith({ ...BASE_STATE, filters: [`name:is:${EVENT_NAME_IN_REGISTRY}`] });
  });

  it("«Показать все» asks for 1000 rows", async () => {
    const { breakdownRequests } = setup();
    await eventTable();
    fireEvent.click(within(eventsRegion()).getByRole("button", { name: "Показать все" }));
    await waitFor(() => expect(breakdownRequests().at(-1)?.searchParams.get("limit")).toBe("1000"));
  });

  it("Загрузка: a steady skeleton until the answer", () => {
    setup((route) => (route === "breakdown/name" ? "pending" : undefined));
    expect(within(eventsRegion()).getByRole("status", { name: "Загрузка событий" })).toBeTruthy();
  });

  it("Пусто: a successful empty answer says «нет данных за период»; under a filter it is «Нет результатов»", async () => {
    const empty: Report = { ...eventBreakdown, data: { breakdown: { dimension: "name", scope: "event", limit: 100, truncated: false, daily_tail_folded: false, rows: [], other: null } } };
    setup((route) => (route === "breakdown/name" ? ok(empty) : undefined));
    expect(await within(eventsRegion()).findByText("Нет данных за период.")).toBeTruthy();
    cleanup();
    url.state = { ...BASE_STATE, filters: ["name:is:signup"] };
    setup((route) => (route === "breakdown/name" ? ok(empty) : undefined));
    expect(await within(eventsRegion()).findByText("Нет результатов")).toBeTruthy();
  });

  it("a search without matches offers to clear it", async () => {
    url.search = "nothing";
    const update = vi.fn();
    url.update = update;
    const empty: Report = { ...eventBreakdown, data: { breakdown: { dimension: "name", scope: "event", limit: 100, truncated: false, daily_tail_folded: false, rows: [], other: null } } };
    const { breakdownRequests } = setup((route) => (route === "breakdown/name" ? ok(empty) : undefined));
    expect(await within(eventsRegion()).findByText("Ничего не найдено")).toBeTruthy();
    expect(breakdownRequests()[0]?.searchParams.get("search")).toBe("nothing");
    fireEvent.click(within(eventsRegion()).getByRole("button", { name: "Очистить поиск" }));
    expect(update).toHaveBeenCalledWith(BASE_STATE, { search: "" });
  });

  it("Частичная ошибка: the failed side is named and the rows stay", async () => {
    const partial = breakdown.cases.find((item) => item.id === "bd-foreign-comparison-internal-error")?.response;
    if (!partial?.data.breakdown) throw new Error("Missing comparison-side internal_error fixture");
    const named: Report = { ...partial, data: { breakdown: { ...partial.data.breakdown, dimension: "name" } } };
    setup((route) => (route === "breakdown/name" ? ok(named) : undefined));
    expect(await within(eventsRegion()).findByText("Сравнение с прошлым периодом: не посчитано из-за ошибки сервера.")).toBeTruthy();
    expect(within(eventsRegion()).getByRole("table")).toBeTruthy();
  });

  it("Разрыв данных: a gap in the period says the values cover its available part; the rows stay", async () => {
    const gapped: Report = { ...eventBreakdown, data_gaps: [{ from: "2026-10-20T00:00:00Z", to: "2026-10-21T00:00:00Z", reason: "journal_new_epoch" }] };
    setup((route) => (route === "breakdown/name" ? ok(gapped) : undefined));
    expect(await within(eventsRegion()).findByText("Часть данных недоступна. Значения посчитаны по доступной части периода.")).toBeTruthy();
    expect(within(eventsRegion()).queryByText(/Данные прошлого периода недоступны/)).toBeNull();
    expect(within(eventsRegion()).getByRole("table")).toBeTruthy();
  });

  it("Разрыв данных в прошлом периоде: only the comparison is said to be missing, the values are not called partial", async () => {
    const gapped: Report = { ...eventBreakdown, data_gaps: [{ from: "2026-09-20T00:00:00Z", to: "2026-09-21T00:00:00Z", reason: "restore_backup_older_than_replay", in_comparison: true }] };
    setup((route) => (route === "breakdown/name" ? ok(gapped) : undefined));
    expect(await within(eventsRegion()).findByText("Данные прошлого периода недоступны.")).toBeTruthy();
    expect(within(eventsRegion()).queryByText(/Часть данных недоступна/)).toBeNull();
    expect(within(eventsRegion()).getByRole("table")).toBeTruthy();
  });

  it("Устарело: the freshness marker sits with the rows", async () => {
    const stale: Report = { ...eventBreakdown, generated_at: new Date(Date.parse(eventBreakdown.freshness.processed_until) + 600_000).toISOString() };
    setup((route) => (route === "breakdown/name" ? ok(stale) : undefined));
    expect(await within(eventsRegion()).findByText(plain(staleMarkerText(stale) ?? "missing marker"))).toBeTruthy();
    expect(within(eventsRegion()).getByRole("table")).toBeTruthy();
  });

  it.each([
    ["Нет прав", "err-insufficient-role-primary-goal", "Недостаточно прав"],
    ["Ошибка сервера", "err-internal-error", "Ошибка сервера"],
    ["Временно недоступно", "err-temporarily-unavailable", "Временно недоступно"],
    ["Очередь отчётов", "err-rate-limited-org", "Отчёты в очереди"],
  ])("%s: the events block explains and shows no rows; the property panel stays", async (_state, id, text) => {
    setup((route) => (route === "breakdown/name" ? errorOf(id, id === "err-insufficient-role-primary-goal" ? {} : { "Retry-After": "60" }) : undefined));
    expect(await within(eventsRegion()).findByText(text)).toBeTruthy();
    expect(within(eventsRegion()).queryByRole("table")).toBeNull();
    expect(await within(propertiesRegion()).findByText("Ждёт одобрения")).toBeTruthy();
  });

  it("Период недоступен: one «Показать за …» for the screen that moves to the allowed period", async () => {
    const update = vi.fn();
    url.update = update;
    setup((route) => (route === "breakdown/name" ? errorOf("err-raw-not-retained-overview-filters") : undefined));
    fireEvent.click(await screen.findByRole("button", { name: "Показать за 13\u00A0авг.\u00A0– 10\u00A0нояб.\u00A02026" }));
    expect(update).toHaveBeenCalledWith(expect.objectContaining({ period: { kind: "custom", from: "2026-08-13", to: "2026-11-10" } }));
  });

  it("a project being deleted gets the deletion screen without its events", async () => {
    setup((route) => (route === "breakdown/name" ? errorOf("err-project-deleting") : route === "projects" ? ok(projectListWith(projectDeleting)) : undefined));
    expect(await screen.findByRole("heading", { name: "Проект удаляется" })).toBeTruthy();
    expect(screen.queryByRole("table")).toBeNull();
  });

  it("a held project gets the hold screen, not a word about deletion", async () => {
    const { view } = setup((route) => (route === "breakdown/name" ? errorOf("err-project-deleting") : route === "projects" ? ok(projectListWith(projectOnHold)) : undefined));
    expect(await screen.findByText(`${HOLD_TEXT.project}.`)).toBeTruthy();
    expect(view.container.textContent).not.toMatch(/удал/i);
  });

  it("the property panel lists the project's keys with their status in words; only a reportable key opens its values", async () => {
    setup();
    const panel = propertiesRegion();
    expect(await within(panel).findByText("Ждёт одобрения")).toBeTruthy();
    expect(within(panel).getByText(/Общий список ключей проекта/)).toBeTruthy();
    for (const status of ["Разрешён", "Ждёт одобрения", "Запрещён", "Запрещён автоматически: в проекте больше 100 ключей", "Исключён из отчётов: больше 100 000 значений в сутки", "Данные ключа удалены"]) {
      expect(within(panel).getAllByText(status).length).toBeGreaterThan(0);
    }
    const links = within(panel).getAllByRole("link");
    expect(links.map((link) => link.textContent)).toEqual(["Значения свойства plan"]);
    expect(links[0]?.getAttribute("href")).toBe(`/o/${ORG}/p/${PROJECT}/reports/prop%3Aplan?from=2026-10-12&to=2026-11-11`);
  });

  it("with an event chosen by a filter, the values open for that event", async () => {
    url.state = { ...BASE_STATE, period: { kind: "preset", preset: "31d" }, filters: [`name:is:${EVENT_NAME_IN_REGISTRY}`] };
    setup();
    await within(propertiesRegion()).findByText("Ждёт одобрения");
    const link = await within(propertiesRegion()).findByRole("link", { name: "Значения свойства plan" });
    expect(link.getAttribute("href")).toBe(`/o/${ORG}/p/${PROJECT}/reports/prop%3Aplan?filter=name%3Ais%3A${EVENT_NAME_IN_REGISTRY}`);
    expect(within(propertiesRegion()).getByText(/для события/)).toBeTruthy();
  });

  it("a failed key registry fails only its panel: the events table stays", async () => {
    setup((route) => (route === "properties" ? errorOf("err-temporarily-unavailable", { "Retry-After": "60" }) : undefined));
    expect(await within(propertiesRegion()).findByText("Временно недоступно")).toBeTruthy();
    expect(await eventTable()).toBeTruthy();
  });

  it("has no accessibility violations with data, sources, goals and keys", async () => {
    const { view } = setup();
    const table = await eventTable();
    await waitFor(() => expect(lastCells(rowOf(table, EVENT_NAME_IN_REGISTRY))[1]).toContain(browserEventGoal.name));
    await within(propertiesRegion()).findByText("Ждёт одобрения");
    await expectNoAxeViolations(view.container);
  });
});
