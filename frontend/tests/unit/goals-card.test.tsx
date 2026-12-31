// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { GoalsCard } from "@/components/goals/goals-card";
import type { components } from "@/lib/api/schema.gen";
import { staleMarkerText } from "@/lib/reports/freshness";
import type { ReportParams } from "@/lib/reports/report-queries";
import type { Report } from "@/lib/reports/types";
import { parseGoalId, type GoalId } from "@/lib/url/ids";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { browserEventGoal, serverEventGoal } from "../../fixtures/dto/goals-list";
import { goalsReport, goalsReportEmpty } from "../../fixtures/dto/goals-report-empty";
import { expectNoAxeViolations } from "./support/axe";
import { errorOf, ok, ORG, PROJECT, recordingServices, type Answer, type RecordedRequest } from "./support/goals-harness";
import { plain } from "./support/plain-text";

/**
 * The goals card of the overview (4-02 S9): a compact `getGoalsReport` — up
 * to ten goals with their events and conversion, a server goal without a
 * conversion of visitors — where a click on a goal chooses it for the whole
 * screen (`goal` in the URL) and «Все цели» opens the goals screen in the same
 * context.
 */

type GoalRow = components["schemas"]["GoalsResult"]["rows"][number];

afterEach(cleanup);

const PARAMS: ReportParams = { range: { from: "2026-10-12", to: "2026-11-11" }, timezone: "Europe/Kyiv", compare: "previous_period", filters: ["browser:is:Chrome"], goal: null };
const GOALS_HREF = `/o/${ORG}/p/${PROJECT}/goals?compare=previous_period`;

function goalIdOf(value: string): GoalId {
  const parsed = parseGoalId(value);
  if (parsed === null) throw new Error(`Not a goal id: ${value}`);
  return parsed;
}

interface Setup {
  readonly selected?: GoalId | null;
  readonly answer?: (request: RecordedRequest) => Answer | undefined;
}

function setup({ selected = null, answer }: Setup = {}) {
  const recording = recordingServices((request) => answer?.(request) ?? (request.route === "reports/goals" ? ok(goalsReport) : { status: 404, body: { code: "not_found", message: "Нет." } }));
  const onSelectGoal = vi.fn();
  const onResetFilters = vi.fn();
  const view = render(<GoalsCard scope={{ organizationId: ORG, projectId: PROJECT, environment: "production" }} params={{ ...PARAMS, goal: selected }} compare
    selectedGoal={selected} onSelectGoal={onSelectGoal} goalsHref={GOALS_HREF} filters={PARAMS.filters} onResetFilters={onResetFilters} onShowPeriod={vi.fn()} />, { wrapper: recording.wrapper });
  return { ...recording, view, onSelectGoal, onResetFilters };
}

const card = () => screen.getByRole("region", { name: "Цели" });
const table = async () => within(card()).findByRole("table", { name: "Цели за период" });
const rowOf = async (name: string) => {
  const row = within(await table()).getAllByRole("row").find((item) => (item.textContent ?? "").includes(name));
  if (!row) throw new Error(`No row ${name}`);
  return row;
};

const rowFor = (index: number): GoalRow => ({
  goal_id: `goal_01j3tw4000e00800000000${String(index).padStart(4, "0")}`, name: `Цель ${index}`, source_class: "public_browser",
  metrics: [{ key: "goal_events", unit: "count", value: 100 - index, estimate: false, suppressed: false, change_kind: "relative" }],
});

describe("GoalsCard", () => {
  it("asks for the goals report of the screen's period, comparison and filters, without a goal", async () => {
    const { sent } = setup({ selected: goalIdOf(browserEventGoal.id) });
    await table();
    const [request] = sent("GET", "reports/goals");
    expect(request?.url.searchParams.get("from")).toBe("2026-10-12");
    expect(request?.url.searchParams.get("compare")).toBe("previous_period");
    expect(request?.url.searchParams.getAll("filter")).toEqual(["browser:is:Chrome"]);
    expect(request?.url.searchParams.has("goal_id")).toBe(false);
  });

  it("a browser goal shows its events and conversion; a server goal its events without a conversion", async () => {
    setup();
    const browser = await rowOf(browserEventGoal.name);
    expect(browser.textContent).toContain("52");
    expect(browser.textContent).toMatch(/3,9\s%/);
    const server = await rowOf(serverEventGoal.name);
    expect(server.textContent).toContain("Не считается");
    expect(server.textContent).not.toMatch(/\d\s%/);
  });

  it("a browser goal without a conversion says why, in the same quiet style as a server goal", async () => {
    // A period without visits: the conversion has no denominator (overview-zero, QA of 4-02 S10).
    const row: GoalRow = {
      ...rowFor(1), name: "Без визитов",
      metrics: [
        { key: "conversion_rate", unit: "fraction", value: null, reason: "no_denominator", estimate: true, suppressed: false, change_kind: "absolute", change: null, change_reason: "no_value" },
        { key: "goal_events", unit: "count", value: 0, estimate: false, suppressed: false, change_kind: "relative" },
      ],
    };
    const report: Report = { ...goalsReport, data: { ...goalsReport.data, goals: { rows: [row, ...(goalsReport.data.goals?.rows ?? [])] } } };
    setup({ answer: (request) => (request.route === "reports/goals" ? ok(report) : undefined) });
    const [, conversion] = within(await rowOf("Без визитов")).getAllByRole("cell");
    if (conversion === undefined) throw new Error("No conversion cell");
    const reason = within(conversion).getByText("Нет данных для расчёта");
    const server = within(await rowOf(serverEventGoal.name)).getByText("Не считается");
    expect(reason.className).toBe(server.className);
    // Not counted by design, and the title says why; not an error.
    expect(server.getAttribute("title")).toBe("У событий серверной цели нет посетителя, поэтому конверсия не считается");
    expect(reason.closest(".font-semibold")).toBeNull();
  });

  it("a click on a goal chooses it for the screen", async () => {
    const { onSelectGoal } = setup();
    fireEvent.click(within(await rowOf(serverEventGoal.name)).getByRole("button", { name: `Выбрать цель ${serverEventGoal.name}` }));
    expect(onSelectGoal).toHaveBeenCalledWith(serverEventGoal.id);
  });

  it("the chosen goal is marked; a click on it again takes it away", async () => {
    const { onSelectGoal } = setup({ selected: goalIdOf(browserEventGoal.id) });
    const button = within(await rowOf(browserEventGoal.name)).getByRole("button", { name: `Выбрать цель ${browserEventGoal.name}` });
    expect(button.getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(button);
    expect(onSelectGoal).toHaveBeenCalledWith(null);
  });

  it("shows ten goals at most and «Все цели» leads to the goals screen in the same context", async () => {
    const many: Report = { ...goalsReport, data: { goals: { rows: Array.from({ length: 12 }, (_, index) => rowFor(index + 1)) } } };
    setup({ answer: (request) => (request.route === "reports/goals" ? ok(many) : undefined) });
    expect(within(await table()).getAllByRole("row")).toHaveLength(11);
    expect(within(card()).getByRole("link", { name: "Все цели" }).getAttribute("href")).toBe(GOALS_HREF);
  });

  it("Загрузка: a steady skeleton", () => {
    setup({ answer: (request) => (request.route === "reports/goals" ? "pending" : undefined) });
    expect(within(card()).getByRole("status", { name: "Загрузка целей" })).toBeTruthy();
  });

  it("Пусто: no goals is said so, with the way to the goals screen", async () => {
    setup({ answer: (request) => (request.route === "reports/goals" ? ok(goalsReportEmpty) : undefined) });
    expect(await within(card()).findByText("В проекте пока нет целей.")).toBeTruthy();
    expect(within(card()).getByRole("link", { name: "Все цели" })).toBeTruthy();
  });

  it("Устарело: the freshness marker sits with the goals", async () => {
    const stale: Report = { ...goalsReport, generated_at: new Date(Date.parse(goalsReport.freshness.processed_until) + 600_000).toISOString() };
    setup({ answer: (request) => (request.route === "reports/goals" ? ok(stale) : undefined) });
    expect(await within(card()).findByText(plain(staleMarkerText(stale) ?? "missing"))).toBeTruthy();
  });

  it.each([
    ["Ошибка сервера", "err-internal-error", "Ошибка сервера"],
    ["Очередь отчётов", "err-goals-report-queued", "Отчёты в очереди"],
  ])("%s: the card explains and shows no goals", async (_name, id, text) => {
    setup({ answer: (request) => (request.route === "reports/goals" ? errorOf(id, { "Retry-After": "60" }) : undefined) });
    expect(await within(card()).findByText(text)).toBeTruthy();
    expect(within(card()).queryByRole("table")).toBeNull();
  });

  it("goal names are text, never markup", async () => {
    const hostile: Report = { ...goalsReport, data: { goals: { rows: HOSTILE_STRINGS.map((item, index) => ({ ...rowFor(index + 1), name: item.value })) } } };
    setup({ answer: (request) => (request.route === "reports/goals" ? ok(hostile) : undefined) });
    await table();
    for (const item of HOSTILE_STRINGS) expect(card().textContent).toContain(item.visible);
    expect(document.querySelector(HOSTILE_MARKUP_SELECTOR)).toBeNull();
  });

  it("has no accessibility violations", async () => {
    const { view } = setup({ selected: goalIdOf(browserEventGoal.id) });
    await table();
    await waitFor(() => expect(within(card()).queryByRole("status")).toBeNull());
    await expectNoAxeViolations(view.container);
  });
});
