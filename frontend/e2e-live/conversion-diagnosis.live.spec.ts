import { expect, test, type Page } from "@playwright/test";

import {
  createLiveFunnel, createLiveGoal, expectNoAxeViolations, journeyRun, removeRunItems, sendVisits,
  type JourneyRun, type LiveItem,
} from "../e2e-shared/goals-live-flow";
import { asDemoOwner, useDemoSession } from "../e2e-shared/live-session";
import { demoStand, openDemoOverview, reportPath, waitForReportScreen, type DemoStand } from "../e2e-shared/report-live-flow";

/**
 * The plan's conversion diagnosis (4-02) on the local staging stand. Four
 * visitors of this run reach the checkout page — two from «paid», who sign
 * up, two from «social», who do not. The owner picks the signup goal on the
 * overview, turns on the comparison, reads the goal's KPI, filters by the
 * «social» source from the detailed «UTM-источник» report, opens the funnel from
 * the sidebar with that filter and sees the drop at the last step, takes the
 * filter off and walks Back and Forward with the period kept. Answers that
 * arrive in reverse order leave the screen on the last request's answer, and
 * axe finds nothing at WCAG AA on the portfolio, events, goals and the funnel
 * editor.
 */

const JOURNEY_TIMEOUT_MS = 360_000;
const ALL = [4, 4, 2];
const SOCIAL = [2, 2, 0];

// The stand's values are read when a test runs: `--list` loads this file without a stand.
const run: JourneyRun = journeyRun();
const goalName = `Регистрация ${run.id}`;
const funnelName = `Диагностика ${run.id}`;
const social = run.source("social");
let funnel: LiveItem | null = null;

const projectPath = (stand: DemoStand): string => `/o/${stand.organization}/p/${stand.project}`;
const chips = (page: Page) => page.getByRole("list", { name: "Применённые фильтры" });
const socialChip = (page: Page) => chips(page).getByText(`UTM-источник равно ${social}`);
const steps = (page: Page) => page.getByRole("region", { name: "Отчёт воронки" }).getByRole("table", { name: "Шаги воронки" });
/** «Дошли» of each step, in order: the first cell of each body row. */
const reached = async (page: Page): Promise<number[]> => (await steps(page).locator("tbody tr td:first-of-type").allTextContents())
  .map((text) => Number.parseInt(text.replace(/\D/g, ""), 10));
const goalEvents = (page: Page) => page.getByRole("list", { name: "Показатели" }).getByRole("listitem").filter({ hasText: "Достижения цели" });

function funnelOfRun(): LiveItem {
  if (funnel === null) throw new Error("The run's funnel was not created");
  return funnel;
}

test.describe.configure({ mode: "serial", timeout: JOURNEY_TIMEOUT_MS });

test.beforeAll(async ({ browser }) => {
  const stand = demoStand();
  funnel = await asDemoOwner(browser, async ({ request }) => {
    await sendVisits(browser, request, stand, run, [
      { source: run.source("paid"), signsUp: true }, { source: run.source("paid"), signsUp: true },
      { source: social, signsUp: false }, { source: social, signsUp: false },
    ]);
    await createLiveGoal(request, stand, { name: goalName, match: { type: "event", name: run.signup } });
    return createLiveFunnel(request, stand, {
      name: funnelName, steps: [{ type: "pageview", path: run.landing }, { type: "pageview", path: run.checkout }, { type: "event", name: run.signup }],
    });
  });
});

test.afterAll(async ({ browser }) => {
  await asDemoOwner(browser, ({ request }) => removeRunItems(request, demoStand(), run));
});

test.beforeEach(async ({ context }) => { await useDemoSession(context); });

test("goal → comparison → a source as a filter → the funnel with that filter → off → Back and Forward keep the period", async ({ page }) => {
  const stand = demoStand();
  await openDemoOverview(page, stand);
  await page.getByRole("group", { name: "Готовые периоды" }).getByRole("button", { name: "7 дней" }).click();
  await expect(page).toHaveURL(/[?&]period=7d(?:&|$)/);
  await page.getByRole("combobox", { name: "Цель" }).selectOption({ label: goalName });
  await expect(page).toHaveURL(/[?&]goal=goal_/);
  // The checkbox follows the URL, so its state changes after the navigation, not on the click itself.
  await page.getByRole("checkbox", { name: "Сравнить с прошлым периодом" }).click();
  await expect(page).toHaveURL(/[?&]compare=previous_period(?:&|$)/);
  await waitForReportScreen(page, "Обзор проекта");

  // The goal's KPI: the run's two signups; the week before had none of this run's events, so no base to compare with
  // (metrics.md: prev = 0 → no_baseline; a stand younger than two weeks gives incomplete_baseline first).
  await expect(goalEvents(page).locator(".kpi-value .precise-value")).toHaveText(/^2(?!\d)/);
  await expect(goalEvents(page)).toContainText(/(?:Нет|Неполная) база для сравнения/);

  const sources = page.getByRole("region", { name: "Источники", exact: true });
  await sources.getByRole("tab", { name: "UTM-источники" }).click();
  await sources.getByRole("link", { name: "Все — UTM-источники" }).click();
  await waitForReportScreen(page, "UTM-источник");
  await expect(page).toHaveURL(new RegExp(`${reportPath(stand, "utm_source")}\\?`));
  // The run's source among every other run's: search narrows the rows to it.
  await page.getByRole("searchbox", { name: "Поиск по значениям" }).fill(social);
  await page.getByRole("table").getByRole("button", { name: social, exact: true }).click();
  await expect(socialChip(page)).toBeVisible();

  await page.getByRole("navigation", { name: "Разделы" }).getByRole("link", { name: "Воронки", exact: true }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Воронки" })).toBeVisible();
  await page.getByRole("region", { name: "Воронки проекта" }).getByRole("link", { name: funnelName }).click();
  await waitForReportScreen(page, funnelName);
  await expect(page).toHaveURL(/[?&]period=7d(?:&|$)/);
  await expect(socialChip(page)).toBeVisible();
  // The drop: the «social» visitors reach the checkout, nobody signs up.
  await expect.poll(() => reached(page)).toEqual(SOCIAL);

  await page.getByRole("button", { name: `Удалить фильтр: UTM-источник равно ${social}` }).click();
  await expect(socialChip(page)).toHaveCount(0);
  await expect.poll(() => reached(page)).toEqual(ALL);

  await page.goBack();
  await expect(socialChip(page)).toBeVisible();
  await expect.poll(() => reached(page)).toEqual(SOCIAL);
  await expect(page).toHaveURL(/[?&]period=7d(?:&|$)/);
  await page.goForward();
  await expect(socialChip(page)).toHaveCount(0);
  await expect.poll(() => reached(page)).toEqual(ALL);
  await expect(page).toHaveURL(/[?&]period=7d(?:&|$)/);
});

test("answers in reverse order: the screen keeps the answer to the last request", async ({ page }) => {
  const stand = demoStand();
  const { id } = funnelOfRun();
  let lastServed = (): void => undefined;
  const lastIsServed = new Promise<void>((resolve) => { lastServed = resolve; });
  let staleServed = (): void => undefined;
  const staleIsServed = new Promise<void>((resolve) => { staleServed = resolve; });
  let isHolding = false;
  // The filtered report's answer is held until the unfiltered one has been shown.
  await page.route((url) => url.pathname.endsWith(`/reports/funnels/${id}`), async (route) => {
    const response = await route.fetch();
    if (!isHolding && new URL(route.request().url()).searchParams.has("filter")) {
      isHolding = true;
      await lastIsServed;
      await route.fulfill({ response });
      staleServed();
      return;
    }
    await route.fulfill({ response });
    lastServed();
  });

  const query = new URLSearchParams({ period: "7d", filter: `utm_source:is:${social}` });
  await page.goto(`${projectPath(stand)}/funnels/${id}?${query.toString()}`);
  await expect(socialChip(page)).toBeVisible();
  await page.getByRole("button", { name: `Удалить фильтр: UTM-источник равно ${social}` }).click();
  await expect.poll(() => reached(page)).toEqual(ALL);

  await staleIsServed;
  // Two frames for React to commit whatever the stale answer would change.
  await page.evaluate(() => new Promise((resolve) => { requestAnimationFrame(() => requestAnimationFrame(resolve)); }));
  expect(await reached(page)).toEqual(ALL);
  await expect(socialChip(page)).toHaveCount(0);
});

test("axe finds nothing at WCAG AA on the portfolio, events, goals and the funnel editor", async ({ page }) => {
  const stand = demoStand();
  for (const [path, heading] of [
    [`/o/${stand.organization}/projects`, "Проекты"],
    [`${projectPath(stand)}/events`, "События"],
    [`${projectPath(stand)}/goals`, "Цели"],
    [`${projectPath(stand)}/funnels/new`, "Новая воронка"],
  ] as const) {
    await page.goto(path);
    await waitForReportScreen(page, heading);
    await expectNoAxeViolations(page, heading);
  }
});
