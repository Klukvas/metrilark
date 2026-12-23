import { expect, test, type Page } from "@playwright/test";

import { formatDayRange } from "../src/lib/time/format";

import {
  answerReportsWith, BASE, clearReportError, expectNoAxeViolations, gapsBetween, holdEntity, ORG, PROJECT, PROJECT_NAME,
  recordReportRequestTimes, reportRequests, reportRequestTimes, setNetwork,
} from "./helpers/report-mock";
import { PAGE_CLOCK_START, startPageClock } from "./helpers/page-clock";

/**
 * The shared report states that need navigation, focus or a repeat
 * (stage-4-screens.md, «Общие состояния»; 4-01 S9), on the detailed report of
 * one dimension. Each state comes from a case of `errors.json` answered by the
 * mock; time is moved with `page.clock`, never waited out, and the mock counts
 * the requests that actually reached it.
 */

const BROWSERS = `${BASE}/reports/browser`;
const heading = (page: Page) => page.getByRole("heading", { level: 1, name: "Браузер" });
const table = (page: Page) => page.getByRole("table");
const breakdowns = (page: Page) => reportRequests(page, "getBreakdownReport");

test("422 raw_not_retained with allowed_period: exactly one «Показать за …», then the report for that period and focus on its heading", async ({ page, context, baseURL }) => {
  await answerReportsWith(context, baseURL, "err-raw-not-retained-overview-filters");
  await page.goto(BROWSERS);
  await expect(page.getByText("Период недоступен")).toBeVisible();
  await expect(page.getByText(/Отчёт можно построить за/)).toHaveCount(1);
  const showPeriod = page.getByRole("button", { name: /^Показать за / });
  await expect(showPeriod).toHaveCount(1);
  await expect(showPeriod).toHaveText("Показать за 13 авг. – 10 нояб. 2026");
  await expect(page.getByRole("button", { name: "Повторить" })).toHaveCount(0);
  await expectNoAxeViolations(page);

  await showPeriod.click();
  await expect(page).toHaveURL(/[?&]from=2026-08-13&to=2026-11-10(?:&|$)/);
  await expect(table(page).getByRole("rowheader")).toHaveCount(5);
  await expect(heading(page)).toBeFocused();
});

for (const [caseId, allowed] of [
  ["err-raw-not-retained-overview-filters", { from: "2026-08-13", to: "2026-11-10" }],
  ["err-history-not-retained", { from: "2025-11-15", to: "2025-11-30" }],
  ["err-range-too-large-timeseries-hour", { from: "2026-10-28", to: "2026-11-10" }],
] as const) {
  test(`overview, 422 ${caseId}: one «Период недоступен» with one «Показать за …» for all six blocks (goals since 4-02 S10), then every block for that period`, async ({ page, context, baseURL }) => {
    await answerReportsWith(context, baseURL, caseId);
    await page.goto(`${BASE}/overview?period=90d`);
    await expect(page.getByText("Отчёт за выбранный период не построен.")).toHaveCount(6);
    await expect(page.getByText("Период недоступен", { exact: true })).toHaveCount(1);
    await expect(page.getByText(/Отчёт можно построить за/)).toHaveCount(1);
    const showPeriod = page.getByRole("button", { name: /^Показать за / });
    await expect(showPeriod).toHaveCount(1);
    await expect(showPeriod).toHaveText(`Показать за ${formatDayRange(allowed.from, allowed.to)}`);
    await expect(page.getByRole("button", { name: "Повторить" })).toHaveCount(0);
    await expectNoAxeViolations(page);

    await showPeriod.click();
    await expect(page).toHaveURL(new RegExp(`[?&]from=${allowed.from}&to=${allowed.to}(?:&|$)`));
    await expect(page.getByRole("heading", { level: 1, name: "Обзор проекта" })).toBeFocused();
    await expect(page.getByText("Период недоступен", { exact: true })).toHaveCount(0);
    await expect(page.getByText("Отчёт за выбранный период не построен.")).toHaveCount(0);
    await expect(page.getByRole("region", { name: "Показатели" }).getByRole("button", { name: "Визиты" })).toBeVisible();
  });
}

test("422 raw_not_retained without allowed_period explains and offers no repeat", async ({ page, context, baseURL }) => {
  await answerReportsWith(context, baseURL, "err-raw-not-retained-whole-period");
  await page.goto(BROWSERS);
  await expect(page.getByText("Период недоступен")).toBeVisible();
  await expect(page.getByText("Подробные данные за этот период уже не хранятся.")).toBeVisible();
  await expect(page.getByRole("button", { name: /^Показать за |^Повторить/ })).toHaveCount(0);
  await expect(table(page)).toHaveCount(0);
});

test("503 reports_restoring: the rest of the dashboard works and nothing is asked again before Retry-After", async ({ page, context, baseURL }) => {
  // errors.json pins Retry-After: 30 for this case, above the transport's 10 s cap: only the screen repeats.
  await startPageClock(page);
  await recordReportRequestTimes(page);
  await answerReportsWith(context, baseURL, "err-reports-restoring");
  await page.goto(BROWSERS);
  await expect(page.getByText("Отчёты восстанавливаются после сбоя")).toBeVisible();
  await expect(page.getByText(/^Повторим автоматически через \d+ с$/)).toBeVisible();
  await expect(page.getByRole("button", { name: "Повторить" })).toBeDisabled();
  expect(await breakdowns(page)).toBe(1);
  await expectNoAxeViolations(page);

  // The rest of the dashboard never depended on the reports: the project settings open and come back.
  await page.getByRole("link", { name: "Настройки и ключи" }).click();
  await expect(page).toHaveURL(new RegExp(`${BASE}/settings$`));
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  await page.goBack();
  await expect(page.getByText("Отчёты восстанавливаются после сбоя")).toBeVisible();
  const asked = await breakdowns(page);

  await clearReportError(context);
  await page.clock.fastForward(31_000);
  await expect(table(page).getByRole("rowheader")).toHaveCount(5);
  expect(await breakdowns(page)).toBe(asked + 1);
  const times = await reportRequestTimes(page, "getBreakdownReport");
  expect(gapsBetween(times).every((gap) => gap >= 30_000), times.join(", ")).toBe(true);
});

test("429 of the organization queue repeats not earlier than Retry-After, three times, then offers «Повторить»", async ({ page, context, baseURL }) => {
  await startPageClock(page);
  await recordReportRequestTimes(page);
  await answerReportsWith(context, baseURL, "err-rate-limited-org");
  await page.goto(BROWSERS);
  await expect.poll(() => breakdowns(page)).toBe(1);
  await expect(page.getByText("Отчёты в очереди")).toHaveCount(0);

  for (let repeat = 2; repeat <= 4; repeat += 1) {
    // Retry-After: 5 plus at most 100 ms of jitter.
    await page.clock.fastForward(5_200);
    await expect.poll(() => breakdowns(page)).toBe(repeat);
  }
  await expect(page.getByText("Отчёты в очереди")).toBeVisible();
  const times = await reportRequestTimes(page, "getBreakdownReport");
  expect(times).toHaveLength(4);
  expect(gapsBetween(times).every((gap) => gap >= 5_000), times.join(", ")).toBe(true);

  const retry = page.getByRole("button", { name: "Повторить" });
  await expect(retry).toBeDisabled();
  await page.clock.fastForward(5_200);
  await expect(retry).toBeEnabled();
  // No fourth automatic repeat: the user decides.
  expect(await breakdowns(page)).toBe(4);

  await clearReportError(context);
  await retry.click();
  await expect(table(page).getByRole("rowheader")).toHaveCount(5);
  expect(await breakdowns(page)).toBe(5);
});

test("503 temporarily_unavailable is neither zero nor an empty screen", async ({ page, context, baseURL }) => {
  await answerReportsWith(context, baseURL, "err-temporarily-unavailable");
  await page.goto(BROWSERS);
  // The transport repeats a 503 up to three times by Retry-After: 2 before the screen sees it.
  await expect(page.getByText("Временно недоступно")).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Отчёт не загрузился. Это не нулевые данные.")).toBeVisible();
  await expect(page.getByText("Нет данных за период.")).toHaveCount(0);
  await expect(page.getByText("Нет результатов")).toHaveCount(0);
  await expect(table(page)).toHaveCount(0);
  await expect(heading(page)).toBeVisible();
});

test("503 temporarily_unavailable: one request and at most three automatic repeats over ten minutes, the failure on screen all the time, then «Повторить»", async ({ page, context, baseURL }) => {
  // Retry-After: 15 is above the transport's 10 s cap: every request the mock counts is one cycle of the screen (D4).
  await startPageClock(page);
  await answerReportsWith(context, baseURL, "local-temporarily-unavailable-long-wait");
  await page.goto(BROWSERS);
  const failure = page.getByRole("alert").filter({ hasText: "Временно недоступно" });
  await expect(failure).toBeVisible();
  expect(await breakdowns(page)).toBe(1);
  // A mark on the node: a remounted failure (and its alert announced again) would lose it.
  await failure.evaluate((node) => { node.setAttribute("data-e2e-first-alert", ""); });

  for (let elapsed = 5; elapsed <= 600; elapsed += 5) {
    await page.clock.runFor(5_000);
    await expect(page.getByRole("status", { name: "Загрузка отчёта" }), `skeleton at +${elapsed} s`).toHaveCount(0);
    await expect(page.locator("[data-e2e-first-alert]"), `alert replaced at +${elapsed} s`).toHaveText("Временно недоступно");
  }
  expect(await breakdowns(page)).toBe(1 + 3);
  await expect(page.getByRole("button", { name: "Повторить" })).toBeEnabled();

  await clearReportError(context);
  await page.getByRole("button", { name: "Повторить" }).click();
  await expect(table(page).getByRole("rowheader")).toHaveCount(5);
  expect(await breakdowns(page)).toBe(1 + 3 + 1);
});

/**
 * Lets the page finish what the last clock step started (the in-page mock's
 * answers, React's renders) without moving its clock: a few macrotasks over a
 * `MessageChannel`, which `page.clock` does not fake.
 */
async function settle(page: Page): Promise<void> {
  await page.evaluate(() => new Promise<void>((resolve) => {
    const channel = new MessageChannel();
    let hops = 10;
    channel.port1.onmessage = () => {
      hops -= 1;
      if (hops === 0) { channel.port1.close(); resolve(); } else channel.port2.postMessage(null);
    };
    channel.port2.postMessage(null);
  }));
}

/**
 * Moves the paused page clock in small steps until `isReached`, at most `limitMs`
 * of page time. The page settles after each step, so how far the clock goes
 * depends on the page's timers, not on how fast the machine runs it.
 */
async function advanceUntil(page: Page, isReached: () => Promise<boolean>, limitMs: number, stepMs = 100): Promise<number> {
  for (let elapsed = 0; elapsed <= limitMs; elapsed += stepMs) {
    await settle(page);
    if (await isReached()) return elapsed;
    await page.clock.runFor(stepMs);
  }
  throw new Error(`not reached within ${limitMs} ms of page time`);
}

test("503 temporarily_unavailable with a short Retry-After: the transport's and the screen's repeats both end", async ({ page, context, baseURL }) => {
  // A paused clock: page time moves only by this test's steps, so a slow machine cannot spend it.
  await startPageClock(page);
  await page.clock.pauseAt(new Date(PAGE_CLOCK_START.getTime() + 1_000));
  await answerReportsWith(context, baseURL, "err-temporarily-unavailable");
  await page.goto(BROWSERS);
  const skeleton = page.getByRole("status", { name: "Загрузка отчёта" });
  const failure = page.getByRole("alert").filter({ hasText: "Временно недоступно" });
  // Each screen cycle is one request and the transport's three repeats by Retry-After: 2 (read-retry.ts).
  const limit = (1 + 3) * (1 + 3);

  // The first cycle loads until the transport gives up: within its 30 s budget (READ_RETRY_BUDGET_MS).
  await advanceUntil(page, async () => await failure.count() === 1, 30_000);
  expect(await breakdowns(page)).toBe(1 + 3);
  // From then on the failure stays on screen through every repeat: no skeleton, never zero.
  for (let elapsed = 0; elapsed < 300; elapsed += 2) {
    await page.clock.runFor(2_000);
    await settle(page);
    await expect(skeleton, `skeleton at +${elapsed + 2} s`).toHaveCount(0);
    await expect(failure, `failure at +${elapsed + 2} s`).toHaveCount(1);
  }
  const settled = await breakdowns(page);
  expect(settled).toBeLessThanOrEqual(limit);
  await page.clock.runFor(600_000);
  await settle(page);
  expect(await breakdowns(page)).toBe(settled);
  await expect(page.getByRole("button", { name: "Повторить" })).toBeEnabled();
});

test("offline: «Нет соединения», a repeat waits for the network and then brings the data", async ({ page, context, baseURL }) => {
  await answerReportsWith(context, baseURL, "err-internal-error");
  await page.goto(BROWSERS);
  await expect(page.getByText("Ошибка сервера")).toBeVisible();
  expect(await breakdowns(page)).toBe(1);
  await setNetwork(context, page, true);
  await expect(page.getByText("Нет соединения")).toHaveCount(0);

  await setNetwork(context, page, false);
  await expect(page.getByText("Нет соединения")).toBeVisible();
  await expectNoAxeViolations(page);
  await clearReportError(context);
  await page.getByRole("button", { name: "Повторить" }).click();
  // Paused by react-query while offline: the request never leaves.
  await expect(table(page)).toHaveCount(0);
  expect(await breakdowns(page)).toBe(1);

  await setNetwork(context, page, true);
  await expect(page.getByText("Нет соединения")).toHaveCount(0);
  await expect(table(page).getByRole("rowheader")).toHaveCount(5);
  expect(await breakdowns(page)).toBe(2);
});

test("409 project_deleting: the deletion screen without the project's data", async ({ page, context, baseURL }) => {
  await answerReportsWith(context, baseURL, "err-project-deleting");
  await page.goto(BROWSERS);
  await expect(page.getByRole("heading", { name: "Проект удаляется" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Настройки проекта" })).toHaveAttribute("href", `${BASE}/settings`);
  await expectNoEntityData(page);
  await expectNoAxeViolations(page);
});

test("409 project_deleting under registry hold: the hold screen, no word about deletion and no data", async ({ page, context, baseURL }) => {
  await answerReportsWith(context, baseURL, "err-project-deleting");
  await holdEntity(context, baseURL, PROJECT);
  await page.goto(BROWSERS);
  await expect(page.getByText(/^Проект временно недоступен/)).toBeVisible();
  await expect(page.getByRole("main")).not.toContainText(/удал/i);
  await expectNoEntityData(page);
  await expectNoAxeViolations(page);
});

test("409 organization_deleting under registry hold: the organization's hold screen", async ({ page, context, baseURL }) => {
  await answerReportsWith(context, baseURL, "err-organization-deleting");
  await holdEntity(context, baseURL, ORG);
  await page.goto(BROWSERS);
  await expect(page.getByText(/^Организация временно недоступна/)).toBeVisible();
  await expect(page.getByRole("main")).not.toContainText(/удал/i);
  await expectNoEntityData(page);
});

/** Nothing of the entity is left on the screen: no report, no context bar with its name. */
async function expectNoEntityData(page: Page): Promise<void> {
  const main = page.getByRole("main");
  await expect(main).not.toContainText(PROJECT_NAME);
  await expect(main.getByRole("table")).toHaveCount(0);
  await expect(heading(page)).toHaveCount(0);
}
