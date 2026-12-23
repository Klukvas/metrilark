// @vitest-environment jsdom
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { HOLD_TEXT } from "@/components/reports/lifecycle-gate";
import { staleMarkerText } from "@/lib/reports/freshness";
import type { Report } from "@/lib/reports/types";
import type { ReportState } from "@/lib/url/report-state";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { browserEventGoal, browserPageviewGoal, goalList, serverEventGoal } from "../../fixtures/dto/goals-list";
import { goalsReport, goalsReportEmpty } from "../../fixtures/dto/goals-report-empty";
import { projectDeleting, projectListWith, projectOnHold } from "../../fixtures/dto/lifecycle";
import { errorOf, ok, setupGoals } from "./support/goals-harness";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

/**
 * The goals report of 4-02 S6 in every shared state: browser goals with their
 * conversion as numerator and denominator, server goals in a group of their own
 * without a conversion, conditions in words, and «Пусто» that says there are no
 * goals (with «Создать цель» for an admin only).
 */

const BASE_STATE: ReportState = {
  environment: "production", period: { kind: "custom", from: "2026-10-12", to: "2026-11-11" }, compare: "previous_period", filters: [], metric: "pageviews", interval: "day", goal: null,
};

vi.mock("@/components/shell/context-bar", () => ({ ContextBar: () => null }));
const url = vi.hoisted((): { state: unknown; update: (...args: unknown[]) => void } => ({ state: null, update: () => undefined }));
vi.mock("@/lib/url/use-report-state", () => ({ useReportState: () => ({ state: url.state, search: "", update: url.update }) }));
url.state = BASE_STATE;
afterEach(() => { cleanup(); url.state = BASE_STATE; url.update = () => undefined; });

const reportRegion = () => screen.getByRole("region", { name: "Отчёт по целям" });
const browserTable = async () => within(reportRegion()).findByRole("table", { name: "Браузерные цели" });
const serverTable = () => within(reportRegion()).getByRole("table", { name: "Серверные цели" });
function rowOf(table: HTMLElement, name: string): HTMLElement {
  const row = within(table).getAllByRole("rowheader").find((cell) => (cell.textContent ?? "").startsWith(name))?.closest("tr");
  if (!row) throw new Error(`No row ${name}`);
  return row;
}

describe("GoalsScreen: the goals report", () => {
  it("asks for the goals report for the header's period, environment, comparison and filters, without a goal", async () => {
    url.state = { ...BASE_STATE, filters: ["browser:is:Chrome"], goal: browserEventGoal.id };
    const { sent } = setupGoals();
    await browserTable();
    const [request] = sent("GET", "reports/goals");
    expect(request?.url.searchParams.get("from")).toBe("2026-10-12");
    expect(request?.url.searchParams.get("compare")).toBe("previous_period");
    expect(request?.url.searchParams.getAll("filter")).toEqual(["browser:is:Chrome"]);
    expect(request?.url.searchParams.has("goal_id")).toBe(false);
    expect(screen.getByRole("heading", { level: 1, name: "Цели" })).toBeTruthy();
  });

  it("a browser goal shows its condition, events and the conversion with numerator and denominator", async () => {
    setupGoals();
    const row = rowOf(await browserTable(), browserEventGoal.name);
    await waitFor(() => expect(row.textContent).toContain("Событие signup · браузер"));
    expect(row.textContent).toContain("52");
    expect(row.textContent).toContain("3,9 %");
    expect(row.textContent).toMatch(/46 из 1\s180 посетителей по дням/);
    expect(row.textContent).toContain("п.п.");
  });

  it("a server goal sits in its own group: «подтверждено сервером», no conversion of visitors", async () => {
    setupGoals();
    await browserTable();
    const table = serverTable();
    expect(within(table).queryByText(browserEventGoal.name)).toBeNull();
    const row = rowOf(table, serverEventGoal.name);
    expect(row.textContent).toContain("Событие invoice.paid · подтверждено сервером");
    expect(row.textContent).toContain("Нет данных о посетителях");
    expect(within(reportRegion()).getByText(/Серверные конверсии не смешиваются с браузерными/)).toBeTruthy();
    expect(within(await browserTable()).queryByText(serverEventGoal.name)).toBeNull();
  });

  it("goal names from the API are text, never markup", async () => {
    const hostile = HOSTILE_STRINGS[0];
    if (!hostile) throw new Error("Missing hostile string");
    const rows = goalsReport.data.goals?.rows ?? [];
    const renamed: Report = { ...goalsReport, data: { goals: { rows: rows.map((row, index) => (index === 0 ? { ...row, name: hostile.value } : row)) } } };
    const { view } = setupGoals({ answer: (request) => (request.route === "reports/goals" ? ok(renamed) : undefined) });
    expect(within(await browserTable()).getByRole("rowheader").textContent).toContain(hostile.visible);
    expect(view.container.querySelector(HOSTILE_MARKUP_SELECTOR)).toBeNull();
  });

  it("Загрузка: a steady skeleton", () => {
    setupGoals({ answer: (request) => (request.route === "reports/goals" ? "pending" : undefined) });
    expect(within(reportRegion()).getByRole("status", { name: "Загрузка целей" })).toBeTruthy();
  });

  it("Пусто: no goals is said so, and an admin gets «Создать цель»", async () => {
    setupGoals({ answer: (request) => (request.route === "reports/goals" ? ok(goalsReportEmpty) : request.route === "goals" && request.method === "GET" ? ok({ items: [] }) : undefined) });
    expect(await within(reportRegion()).findByText("В проекте пока нет целей.")).toBeTruthy();
    expect(within(reportRegion()).getByRole("button", { name: "Создать цель" })).toBeTruthy();
  });

  it("Пусто for a viewer: the same words without any action", async () => {
    setupGoals({ role: "viewer", answer: (request) => (request.route === "reports/goals" ? ok(goalsReportEmpty) : undefined) });
    expect(await within(reportRegion()).findByText("В проекте пока нет целей.")).toBeTruthy();
    expect(within(reportRegion()).queryByRole("button")).toBeNull();
  });

  it("Разрыв данных: a gap in the period says the values cover its available part; the rows stay", async () => {
    const gapped: Report = { ...goalsReport, data_gaps: [{ from: "2026-10-20T00:00:00Z", to: "2026-10-21T00:00:00Z", reason: "journal_new_epoch" }] };
    setupGoals({ answer: (request) => (request.route === "reports/goals" ? ok(gapped) : undefined) });
    expect(await within(reportRegion()).findByText("Часть данных недоступна. Значения посчитаны по доступной части периода.")).toBeTruthy();
    expect(within(reportRegion()).queryByText(/Данные прошлого периода недоступны/)).toBeNull();
    expect(await browserTable()).toBeTruthy();
  });

  it("Разрыв данных в прошлом периоде: only the comparison is said to be missing, the values are not called partial", async () => {
    const gapped: Report = { ...goalsReport, data_gaps: [{ from: "2026-09-20T00:00:00Z", to: "2026-09-21T00:00:00Z", reason: "restore_backup_older_than_replay", in_comparison: true }] };
    setupGoals({ answer: (request) => (request.route === "reports/goals" ? ok(gapped) : undefined) });
    expect(await within(reportRegion()).findByText("Данные прошлого периода недоступны.")).toBeTruthy();
    expect(within(reportRegion()).queryByText(/Часть данных недоступна/)).toBeNull();
    expect(await browserTable()).toBeTruthy();
  });

  it("Устарело: the freshness marker sits with the rows", async () => {
    const stale: Report = { ...goalsReport, generated_at: new Date(Date.parse(goalsReport.freshness.processed_until) + 600_000).toISOString() };
    setupGoals({ answer: (request) => (request.route === "reports/goals" ? ok(stale) : undefined) });
    expect(await within(reportRegion()).findByText(plain(staleMarkerText(stale) ?? "missing"))).toBeTruthy();
    expect(await browserTable()).toBeTruthy();
  });

  it.each([
    ["Нет прав", "err-insufficient-role-primary-goal", "Недостаточно прав"],
    ["Ошибка сервера", "err-internal-error", "Ошибка сервера"],
    ["Временно недоступно", "err-temporarily-unavailable", "Временно недоступно"],
    ["Очередь отчётов", "err-rate-limited-org", "Отчёты в очереди"],
  ])("%s: the report explains and shows no rows; the goal list stays", async (_name, id, text) => {
    setupGoals({ answer: (request) => (request.route === "reports/goals" ? errorOf(id, id === "err-insufficient-role-primary-goal" ? {} : { "Retry-After": "60" }) : undefined) });
    expect(await within(reportRegion()).findByText(text)).toBeTruthy();
    expect(within(reportRegion()).queryByRole("table")).toBeNull();
    expect(await within(screen.getByRole("region", { name: "Цели проекта" })).findAllByText(browserPageviewGoal.name)).toBeTruthy();
  });

  it("Период недоступен: «Показать за …» moves the screen to the allowed period", async () => {
    const update = vi.fn();
    url.update = update;
    setupGoals({ answer: (request) => (request.route === "reports/goals" ? errorOf("err-raw-not-retained-overview-filters") : undefined) });
    fireEvent.click(await screen.findByRole("button", { name: "Показать за 13\u00A0авг.\u00A0– 10\u00A0нояб.\u00A02026" }));
    expect(update).toHaveBeenCalledWith(expect.objectContaining({ period: { kind: "custom", from: "2026-08-13", to: "2026-11-10" } }));
  });

  it("a project being deleted gets the deletion screen; a held one the hold screen", async () => {
    setupGoals({ answer: (request) => (request.route === "reports/goals" ? errorOf("err-project-deleting") : request.route === "projects" ? ok(projectListWith(projectDeleting)) : undefined) });
    expect(await screen.findByRole("heading", { name: "Проект удаляется" })).toBeTruthy();
    cleanup();
    setupGoals({ answer: (request) => (request.route === "reports/goals" ? errorOf("err-project-deleting") : request.route === "projects" ? ok(projectListWith(projectOnHold)) : undefined) });
    expect(await screen.findByText(`${HOLD_TEXT.project}.`)).toBeTruthy();
  });

  it("has no accessibility violations with both groups and the goal list", async () => {
    const { view } = setupGoals();
    await browserTable();
    await within(screen.getByRole("region", { name: "Цели проекта" })).findAllByText(browserPageviewGoal.name);
    await expectNoAxeViolations(view.container);
  });

  it("the goal list shows every goal of the project once, in the order of the list", async () => {
    setupGoals();
    const list = screen.getByRole("region", { name: "Цели проекта" });
    await within(list).findAllByText(browserPageviewGoal.name);
    const items = within(list).getAllByRole("listitem");
    expect(items).toHaveLength(goalList.items.length);
    goalList.items.forEach((goal, index) => expect(items[index]?.textContent?.startsWith(goal.name)).toBe(true));
  });
});
