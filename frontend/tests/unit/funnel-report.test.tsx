// @vitest-environment jsdom
import funnelInput from "@fixtures/dto/funnel.json";
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { staleMarkerText } from "@/lib/reports/freshness";
import type { Report } from "@/lib/reports/types";
import type { ReportState } from "@/lib/url/report-state";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { contractFunnel, eightStepFunnel, funnelList, funnelReportOf, threeStepFunnel } from "../../fixtures/dto/funnels";
import { projectDeleting, projectListWith } from "../../fixtures/dto/lifecycle";
import { expectNoAxeViolations } from "./support/axe";
import { errorOf, ok } from "./support/goals-harness";
import { setupFunnelList, setupFunnelScreen } from "./support/funnels-harness";
import { plain } from "./support/plain-text";

/**
 * The funnel screen of 4-02 S7: the report by step — visitor-days that reached
 * it (an estimate), the loss to the previous step and the share of the first —
 * the conversion as a formula, «Мало данных», why a conversion is missing (not
 * a zero), the shared report states, and the funnel list.
 */

const BASE_STATE: ReportState = {
  environment: "production", period: { kind: "custom", from: "2026-11-01", to: "2026-11-07" }, compare: "previous_period", filters: [], metric: "pageviews", interval: "day", goal: null,
};

// The stub keeps only what the funnel screens decide about the bar: whether it offers a comparison.
vi.mock("@/components/shell/context-bar", () => ({
  ContextBar: ({ hasCompare = true }: { readonly hasCompare?: boolean }) => (hasCompare ? <input type="checkbox" aria-label="Сравнить с прошлым периодом" /> : null),
}));
const url = vi.hoisted((): { state: unknown; update: (...args: unknown[]) => void } => ({ state: null, update: () => undefined }));
vi.mock("@/lib/url/use-report-state", () => ({ useReportState: () => ({ state: url.state, search: "", update: url.update }) }));
const router = vi.hoisted(() => ({ push: vi.fn(), replace: vi.fn() }));
vi.mock("next/navigation", () => ({ useRouter: () => router }));
url.state = BASE_STATE;
afterEach(() => { cleanup(); url.state = BASE_STATE; url.update = () => undefined; router.push.mockReset(); });

type Case = (typeof funnelInput.cases)[number];
const reportCase = (id: string): Report => {
  const found = funnelInput.cases.find((item: Case) => item.id === id);
  if (!found) throw new Error(`Missing funnel case ${id}`);
  return found.response as Report;
};
const funnelResultOf = (report: Report) => {
  const result = report.data.funnel;
  if (result === undefined) throw new Error("Not a funnel report");
  return result;
};
const withResult = (patch: Partial<ReturnType<typeof funnelResultOf>>): Report => {
  const base = reportCase("funnel-after-midnight");
  return { ...base, data: { funnel: { ...funnelResultOf(base), ...patch } } };
};

const reportRegion = () => screen.getByRole("region", { name: "Отчёт воронки" });
/** The report appears once the funnel itself is known. */
const stepsTable = async () => within(await screen.findByRole("region", { name: "Отчёт воронки" })).findByRole("table", { name: "Шаги воронки" });
const isReport = (route: string) => route.startsWith("reports/funnels/");

describe("FunnelScreen: the report", () => {
  it("asks for the funnel's report for the period, environment and filters, without a comparison", async () => {
    url.state = { ...BASE_STATE, filters: ["utm_source:is:newsletter"] };
    const { sent } = setupFunnelScreen();
    await stepsTable();
    const [request] = sent("GET", `reports/funnels/${contractFunnel.id}`);
    expect(request?.url.searchParams.get("from")).toBe("2026-11-01");
    expect(request?.url.searchParams.get("environment")).toBe("production");
    expect(request?.url.searchParams.getAll("filter")).toEqual(["utm_source:is:newsletter"]);
    expect(request?.url.searchParams.has("compare")).toBe(false);
    expect(screen.getByRole("heading", { level: 1, name: contractFunnel.name })).toBeTruthy();
  });

  it("funnel-after-midnight: who reached each step, the loss and the share; the conversion as a plain sentence", async () => {
    setupFunnelScreen();
    const rows = within(await stepsTable()).getAllByRole("row").slice(1);
    expect(rows).toHaveLength(2);
    expect(rows[0]?.textContent).toContain("Просмотр страницы /pricing");
    expect(rows[0]?.textContent).toContain("120");
    expect(rows[0]?.textContent).toMatch(/100\s%/);
    expect(rows[1]?.textContent).toContain("Событие signup");
    expect(rows[1]?.textContent).toContain("45");
    expect(rows[1]?.textContent).toContain("−75");
    expect(rows[1]?.textContent).toMatch(/37,5\s%/);
    expect(within(reportRegion()).getByText(/^37,5\s% дошли до конца: 45 из 120$/)).toBeTruthy();
    expect(within(reportRegion()).queryByText(/Конверсия =/)).toBeNull();
    expect(within(reportRegion()).getByText(/это оценка, а не число людей/)).toBeTruthy();
    expect(within(reportRegion()).queryByText(/visitor/)).toBeNull();
    expect(within(reportRegion()).getByText(/Окно: визит/)).toBeTruthy();
    expect(within(reportRegion()).queryByText(/Мало данных/)).toBeNull();
  });

  it.each(["funnel-data-unavailable", "funnel-foreign-timezone-in-gap"])("%s: «Данные недоступны», no steps and no zero", async (id) => {
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? ok(reportCase(id)) : undefined) });
    expect(await within(await screen.findByRole("region", { name: "Отчёт воронки" })).findByText("Данные недоступны")).toBeTruthy();
    expect(within(reportRegion()).queryByRole("table")).toBeNull();
    expect(within(reportRegion()).queryByText(/0\s%/)).toBeNull();
  });

  it("a foreign timezone: the steps are not counted and the reason is said", async () => {
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? ok(withResult({ steps: null, conversion_rate: null, reason: "timezone_differs_from_project" })) : undefined) });
    expect(await within(await screen.findByRole("region", { name: "Отчёт воронки" })).findByText(/часовой пояс отчёта отличается от пояса проекта/i)).toBeTruthy();
    expect(within(reportRegion()).queryByRole("table")).toBeNull();
  });

  it("no one started: the steps stay, the conversion is not a number", async () => {
    const zero = funnelResultOf(reportCase("funnel-after-midnight")).steps?.map((step) => ({ ...step, visitors: 0, ...(step.dropoff === undefined ? {} : { dropoff: 0 }) })) ?? null;
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? ok(withResult({ steps: zero, conversion_rate: null, reason: "no_denominator", numerator: 0, denominator: 0 })) : undefined) });
    expect(await within(await screen.findByRole("region", { name: "Отчёт воронки" })).findByText(/Конверсия не считается: никто не начал воронку/)).toBeTruthy();
    expect(await stepsTable()).toBeTruthy();
  });

  it("low_sample: «Мало данных» next to the conversion", async () => {
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? ok(withResult({ low_sample: true })) : undefined) });
    expect(await within(await screen.findByRole("region", { name: "Отчёт воронки" })).findByText(/Мало данных/)).toBeTruthy();
  });

  it("eight steps are eight rows in their order", async () => {
    setupFunnelScreen({ funnelId: eightStepFunnel.id });
    const rows = within(await stepsTable()).getAllByRole("row").slice(1);
    expect(rows).toHaveLength(8);
    expect(rows[0]?.textContent).toContain("Просмотр страницы /");
    expect(rows[7]?.textContent).toContain("newsletter_subscribe");
  });

  it("Загрузка: a steady skeleton", async () => {
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? "pending" : undefined) });
    expect(await within(await waitFor(reportRegion)).findByRole("status", { name: "Загрузка воронки" })).toBeTruthy();
  });

  it("Устарело: the freshness marker sits with the steps", async () => {
    const base = reportCase("funnel-after-midnight");
    const stale: Report = { ...base, generated_at: new Date(Date.parse(base.freshness.processed_until) + 600_000).toISOString() };
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? ok(stale) : undefined) });
    expect(await within(await waitFor(reportRegion)).findByText(plain(staleMarkerText(stale) ?? "missing"))).toBeTruthy();
  });

  it.each([
    ["Восстановление", "err-funnel-report-restoring", "Отчёты восстанавливаются после сбоя"],
    ["Ошибка сервера", "err-internal-error", "Ошибка сервера"],
    ["Нет прав", "err-insufficient-role-primary-goal", "Недостаточно прав"],
  ])("%s: the report explains and shows no steps", async (_name, id, text) => {
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? errorOf(id, id === "err-insufficient-role-primary-goal" ? {} : { "Retry-After": "60" }) : undefined) });
    expect(await within(await waitFor(reportRegion)).findByText(text)).toBeTruthy();
    expect(within(reportRegion()).queryByRole("table")).toBeNull();
  });

  it("raw_not_retained with allowed_period: «Показать за …» moves the screen to it", async () => {
    const update = vi.fn();
    url.update = update;
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? errorOf("err-raw-not-retained") : undefined) });
    fireEvent.click(await screen.findByRole("button", { name: "Показать за 15–30\u00A0нояб.\u00A02025" }));
    expect(update).toHaveBeenCalledWith(expect.objectContaining({ period: { kind: "custom", from: "2025-11-15", to: "2025-11-30" } }));
  });

  it("raw_not_retained for the whole period: the reason without a button", async () => {
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? errorOf("err-raw-not-retained-whole-period") : undefined) });
    expect(await screen.findByText("Подробные данные за этот период уже не хранятся.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Показать за/ })).toBeNull();
  });

  it("a project being deleted gets the deletion screen", async () => {
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? errorOf("err-project-deleting") : request.route === "projects" ? ok(projectListWith(projectDeleting)) : undefined) });
    expect(await screen.findByRole("heading", { name: "Проект удаляется" })).toBeTruthy();
  });

  it("has no accessibility violations with the report", async () => {
    const { view } = setupFunnelScreen({ funnelId: threeStepFunnel.id });
    await stepsTable();
    await expectNoAxeViolations(view.container);
  });
});

describe("FunnelScreen: the funnel", () => {
  it("an unknown funnel says so and asks for no report", async () => {
    const { sent } = setupFunnelScreen({ funnelId: "fnl_01j3tw4000e008000000001w77" });
    expect(await screen.findByText("Воронка не найдена: возможно, её удалили.")).toBeTruthy();
    expect(screen.getByRole("link", { name: "Все воронки" })).toBeTruthy();
    expect(sent("GET", /^reports\/funnels\//)).toHaveLength(0);
  });

  it("a funnel deleted while its report is asked says «Воронка не найдена», not that the project is gone", async () => {
    // The project is known to exist by then, so a 404 of the report is the funnel's.
    setupFunnelScreen({ answer: (request) => (isReport(request.route) ? { status: 404, body: { code: "not_found", message: "Воронка не найдена." } } : undefined) });
    expect(await screen.findByText("Воронка не найдена: возможно, её удалили.")).toBeTruthy();
    expect(screen.queryByText("Проект не найден в этой организации.")).toBeNull();
    expect(screen.getByRole("link", { name: "Все воронки" })).toBeTruthy();
  });

  it("offers no comparison: the funnel report has none", async () => {
    setupFunnelScreen({ funnelId: threeStepFunnel.id });
    await stepsTable();
    expect(screen.queryByRole("checkbox", { name: "Сравнить с прошлым периодом" })).toBeNull();
  });

  it("the funnel fails on its own with a retry", async () => {
    setupFunnelScreen({ answer: (request) => (request.route === `funnels/${contractFunnel.id}` ? errorOf("err-funnel-unavailable", { "Retry-After": "60" }) : undefined) });
    expect(await screen.findByRole("button", { name: "Повторить" })).toBeTruthy();
  });

  it("an admin changes the funnel in place; saved, the editor closes", async () => {
    const { sent } = setupFunnelScreen({ funnelId: threeStepFunnel.id });
    fireEvent.click(await screen.findByRole("button", { name: "Изменить" }));
    const editor = await screen.findByRole("form", { name: "Изменение воронки" });
    fireEvent.click(within(editor).getByRole("radio", { name: "6 часов" }));
    fireEvent.click(within(editor).getByRole("button", { name: "Сохранить воронку" }));
    await waitFor(() => expect(sent("PATCH", `funnels/${threeStepFunnel.id}`)).toHaveLength(1));
    await waitFor(() => expect(screen.queryByRole("form")).toBeNull());
  });

  it("deleting asks once, then goes to the funnel list", async () => {
    const { sent } = setupFunnelScreen();
    fireEvent.click(await screen.findByRole("button", { name: "Удалить" }));
    const dialog = screen.getByRole("dialog", { name: "Удалить воронку?" });
    expect(within(dialog).getByText(new RegExp(contractFunnel.name))).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Удалить воронку" }));
    await waitFor(() => expect(sent("DELETE", `funnels/${contractFunnel.id}`)).toHaveLength(1));
    await waitFor(() => expect(router.push).toHaveBeenCalledWith(expect.stringMatching(/\/funnels\?/)));
  });

  it("a viewer reads the report without «Изменить» and «Удалить»", async () => {
    setupFunnelScreen({ role: "viewer" });
    await stepsTable();
    expect(screen.queryByRole("button", { name: "Изменить" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Удалить" })).toBeNull();
  });

  it("funnel and step names are text, never markup", async () => {
    const hostile = { ...contractFunnel, name: HOSTILE_STRINGS[0]?.value ?? "" };
    const steps = HOSTILE_STRINGS.slice(0, 2).map((item) => ({ type: "pageview" as const, path: `/${item.value}` }));
    setupFunnelScreen({ funnels: [{ ...hostile, steps }], report: (funnel) => ({ ...funnelReportOf(threeStepFunnel), data: { funnel: { ...funnelResultOf(funnelReportOf(threeStepFunnel)), steps: funnel.steps.map((match, index) => ({ index: index + 1, match, visitors: 10 - index })) } } }) });
    await stepsTable();
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe(hostile.name);
    for (const step of steps) expect(reportRegion().textContent).toContain(step.path);
    expect(document.querySelector(HOSTILE_MARKUP_SELECTOR)).toBeNull();
  });
});

describe("FunnelsScreen: the list", () => {
  it("every funnel links to its report with the screen's period and filters; steps and window are named", async () => {
    url.state = { ...BASE_STATE, filters: ["utm_source:is:newsletter"] };
    setupFunnelList();
    const links = await screen.findAllByRole("link", { name: /Тарифы → регистрация|Покупка за час|Путь через документацию|Подписка за 6 часов/ });
    expect(links).toHaveLength(funnelList.items.length);
    const href = links[0]?.getAttribute("href") ?? "";
    expect(href).toContain(`/funnels/${contractFunnel.id}?`);
    expect(href).toContain("filter=utm_source%3Ais%3Anewsletter");
    expect(screen.getByText(/3 шага · окно: 1 час/)).toBeTruthy();
    expect(screen.getByRole("link", { name: "Создать воронку" }).getAttribute("href")).toContain("/funnels/new?");
  });

  it("offers no period: the list does not read it, it only travels on to the report", async () => {
    setupFunnelList();
    await screen.findAllByRole("link", { name: /Покупка за час/ });
    expect(screen.queryByRole("group", { name: "Период отчёта" })).toBeNull();
    expect(screen.queryByRole("button", { name: "7 дней" })).toBeNull();
  });

  it("no funnels is said so; a viewer gets no «Создать воронку»", async () => {
    setupFunnelList({ role: "viewer", funnels: [] });
    expect(await screen.findByText("Воронок пока нет.")).toBeTruthy();
    expect(screen.queryByRole("link", { name: "Создать воронку" })).toBeNull();
  });

  it("has no accessibility violations", async () => {
    const { view } = setupFunnelList();
    await screen.findAllByRole("link", { name: /Покупка за час/ });
    await expectNoAxeViolations(view.container);
  });
});
