import { expect, test, type Page } from "@playwright/test";

import {
  createLiveGoal, journeyRun, removeRunItems, sendVisits, type JourneyRun,
} from "../e2e-shared/goals-live-flow";
import { asDemoOwner, useDemoSession } from "../e2e-shared/live-session";
import { demoStand, waitForReportScreen, type DemoStand } from "../e2e-shared/report-live-flow";

/**
 * 4-02 live goals and funnels on the local staging stand. Four visitors of
 * this run walk the demo site — the landing and checkout pages, two of them
 * then sign up. A goal made in the UI counts their signups in the goals
 * report, is renamed and deleted; a funnel made in the UI from three steps
 * counts who reached each step, changes its order and window and is deleted;
 * a step taken from a server goal is refused by the real API at that step.
 */

const SIGNED_UP = 2;
const VISITORS = 4;
/** Visits, the watermark and the screens in one test: above the config's 180 s. */
const JOURNEY_TIMEOUT_MS = 360_000;

// The stand's values are read when a test runs: `--list` loads this file without a stand.
const run: JourneyRun = journeyRun();

const projectPath = (stand: DemoStand): string => `/o/${stand.organization}/p/${stand.project}`;
const goalsList = (page: Page) => page.getByRole("region", { name: "Цели проекта" });
const browserGoals = (page: Page) => page.getByRole("region", { name: "Отчёт по целям" }).getByRole("table", { name: "Браузерные цели" });
const editor = (page: Page) => page.getByRole("form");
const steps = (page: Page) => page.getByRole("region", { name: "Отчёт воронки" }).getByRole("table", { name: "Шаги воронки" });
/** «Дошли» of each step, in order: the first cell of each body row. */
const reached = async (page: Page): Promise<number[]> => (await steps(page).locator("tbody tr td:first-of-type").allTextContents())
  .map((text) => Number.parseInt(text.replace(/\D/g, ""), 10));

test.describe.configure({ mode: "serial", timeout: JOURNEY_TIMEOUT_MS });

test.beforeAll(async ({ browser }) => {
  const stand = demoStand();
  await asDemoOwner(browser, ({ request }) => sendVisits(browser, request, stand, run, [
    { source: run.source("paid"), signsUp: true }, { source: run.source("paid"), signsUp: true },
    { source: run.source("social"), signsUp: false }, { source: run.source("social"), signsUp: false },
  ]));
});

test.afterAll(async ({ browser }) => {
  await asDemoOwner(browser, ({ request }) => removeRunItems(request, demoStand(), run));
});

test.beforeEach(async ({ context }) => { await useDemoSession(context); });

test("a goal made in the UI counts the run's signups, is renamed and deleted", async ({ page }) => {
  const name = `Регистрация ${run.id}`;
  await page.goto(`${projectPath(demoStand())}/goals?period=7d`);
  await waitForReportScreen(page, "Цели");

  await goalsList(page).getByRole("button", { name: "Создать цель", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Новая цель" });
  await dialog.getByLabel("Название").fill(name);
  await dialog.getByRole("radio", { name: "Событие" }).check();
  await dialog.getByLabel("Имя события").fill(run.signup);
  await dialog.getByRole("button", { name: "Создать цель", exact: true }).click();
  await expect(dialog).toHaveCount(0);

  const row = browserGoals(page).getByRole("row").filter({ has: page.getByRole("rowheader", { name, exact: true }) });
  await expect(row).toContainText(`Событие ${run.signup}`);
  // «Достижения цели»: the run's two signups, non-zero.
  await expect(row.getByRole("cell").nth(1)).toHaveText(new RegExp(`^${SIGNED_UP}(?:\\D|$)`));

  await goalsList(page).getByRole("button", { name: `Переименовать цель ${name}`, exact: true }).click();
  const rename = page.getByRole("dialog", { name: "Переименовать цель" });
  await rename.getByLabel("Название").fill(`${name} с сайта`);
  await rename.getByRole("button", { name: "Сохранить название", exact: true }).click();
  await expect(rename).toHaveCount(0);
  await expect(browserGoals(page).getByRole("rowheader", { name: `${name} с сайта`, exact: true })).toBeVisible();

  await goalsList(page).getByRole("button", { name: `Удалить цель ${name} с сайта`, exact: true }).click();
  const remove = page.getByRole("dialog", { name: "Удалить цель?" });
  await remove.getByRole("button", { name: "Удалить цель", exact: true }).click();
  await expect(remove).toHaveCount(0);
  await expect(browserGoals(page).getByRole("rowheader", { name: `${name} с сайта`, exact: true })).toHaveCount(0);
});

test("a funnel made in the UI counts who reached each step, changes its order and window, and is deleted", async ({ page }) => {
  const name = `Покупка ${run.id}`;
  await page.goto(`${projectPath(demoStand())}/funnels/new?period=7d`);
  await expect(page.getByRole("heading", { level: 1, name: "Новая воронка" })).toBeVisible();
  await editor(page).getByLabel("Название воронки", { exact: true }).fill(name);
  await editor(page).getByLabel("Путь страницы шага 1", { exact: true }).fill(run.landing);
  await editor(page).getByLabel("Условие шага 2").selectOption("event");
  await editor(page).getByLabel("Имя события шага 2", { exact: true }).fill(run.signup);
  await editor(page).getByRole("button", { name: "Добавить шаг", exact: true }).click();
  await editor(page).getByLabel("Путь страницы шага 3", { exact: true }).fill(run.checkout);
  await editor(page).getByRole("button", { name: "Создать воронку", exact: true }).click();

  await waitForReportScreen(page, name);
  // Signup before checkout: nobody of this run did that, so the last step is empty.
  await expect.poll(() => reached(page)).toEqual([VISITORS, SIGNED_UP, 0]);
  await expect(page.getByRole("region", { name: "Отчёт воронки" })).toContainText("Окно: визит");

  await page.getByRole("button", { name: "Изменить", exact: true }).click();
  await editor(page).getByRole("button", { name: "Выше — шаг 3", exact: true }).click();
  await editor(page).getByRole("radio", { name: "1 час" }).check();
  await editor(page).getByRole("button", { name: "Сохранить воронку", exact: true }).click();
  await expect(editor(page)).toHaveCount(0);
  // Checkout, then signup — as the visitors walked.
  await expect.poll(() => reached(page)).toEqual([VISITORS, VISITORS, SIGNED_UP]);
  await expect(page.getByRole("region", { name: "Отчёт воронки" })).toContainText("Окно: 1 час");

  await page.getByRole("button", { name: "Удалить", exact: true }).click();
  const remove = page.getByRole("dialog", { name: "Удалить воронку?" });
  await remove.getByRole("button", { name: "Удалить воронку", exact: true }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Воронки" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Воронки проекта" }).getByText(name, { exact: true })).toHaveCount(0);
});

test("a step from a server goal is refused at that step by the real API", async ({ page }) => {
  const stand = demoStand();
  const goal = await createLiveGoal(page.request, stand, {
    name: `Оплата ${run.id}`, match: { type: "event", name: `paid.${run.id}`, source_class: "trusted_server" },
  });
  await page.goto(`${projectPath(stand)}/funnels/new`);
  await editor(page).getByLabel("Название воронки", { exact: true }).fill(`Оплата ${run.id}`);
  await editor(page).getByLabel("Путь страницы шага 1", { exact: true }).fill(run.landing);
  await editor(page).getByLabel("Условие шага 2").selectOption("goal");
  await editor(page).getByLabel("Цель шага 2").selectOption({ label: `${goal.name} · сервер` });
  const created = page.waitForResponse((response) => response.request().method() === "POST" && new URL(response.url()).pathname.endsWith("/funnels"));
  await editor(page).getByRole("button", { name: "Создать воронку", exact: true }).click();
  // The editor sends the step as is: the refusal is the API's, not a check of the form.
  expect((await created).status()).toBe(422);
  await expect(editor(page).getByText("Шаг воронки не может быть серверным событием.")).toBeVisible();
  await expect(editor(page).getByLabel("Цель шага 2")).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByRole("heading", { level: 1, name: "Новая воронка" })).toBeVisible();
});
