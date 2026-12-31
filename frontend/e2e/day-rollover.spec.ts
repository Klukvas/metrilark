import { expect, test, type Page } from "@playwright/test";

import { formatDayRange } from "../src/lib/time/format";

import { startPageClock } from "./helpers/page-clock";
import { answerReportsWith, BASE, reportRequestRanges } from "./helpers/report-mock";

/**
 * The project's midnight with a report open (Europe/Kyiv, the mock project's
 * zone). A preset period counts back from «today», so at midnight its dates move
 * by a day. The screen must roll in one step: the header and every block switch
 * together, each block asks once, what the user was working with (focus, an open
 * «Точные значения») stays, and a failure stays on screen until the new request
 * settles.
 */

/** 21:59:5x UTC is 23:59:5x in Kyiv in winter: midnight is a few seconds away. */
const BEFORE_MIDNIGHT = new Date("2026-12-15T21:59:50Z");
const REQUESTS_KEY = "mlk_report_requests";

const requestCounts = (page: Page) => page.evaluate((key) => JSON.parse(sessionStorage.getItem(key) ?? "{}") as Record<string, number>, REQUESTS_KEY);
const period = (page: Page) => page.getByRole("button", { name: /^Свои даты: / });
/** The report requests that carry dates (the list of dimensions does not). */
const datedRequests = async (page: Page) => (await reportRequestRanges(page)).filter((range) => range.to !== null);
const periodText = (from: string, to: string) => `Свои даты: ${formatDayRange(from, to)} ▾`;

test("overview at midnight: one request per block, the header and the data switch together, focus and the open values stay", async ({ page }) => {
  await startPageClock(page, BEFORE_MIDNIGHT);
  await page.goto(`${BASE}/overview`);
  await expect(page.getByRole("region", { name: "Показатели" }).getByRole("button", { name: "Визиты" })).toBeVisible();
  const values = page.getByRole("region", { name: "Динамика" }).locator("details").filter({ hasText: "Точные значения" });
  await expect(values).toBeVisible();
  for (const name of ["Источники", "Страницы", "Устройства"]) await expect(page.getByRole("region", { name, exact: true }).getByRole("table")).toBeVisible();
  await expect(period(page)).toHaveText(periodText("2026-11-15", "2026-12-15"));

  await values.locator("summary").click();
  await expect(values).toHaveJSProperty("open", true);
  await values.locator("summary").evaluate((node) => { node.setAttribute("data-e2e-focused", ""); });
  await expect(values.locator("summary")).toBeFocused();
  const before = await requestCounts(page);

  // Midnight passes at +10 s; the rest lets the answers arrive.
  await page.clock.runFor(10_000);
  await page.clock.runFor(2_000);
  await expect(period(page)).toHaveText(periodText("2026-11-16", "2026-12-16"));

  const after = await requestCounts(page);
  const asked = Object.fromEntries(Object.keys(after).map((operation) => [operation, (after[operation] ?? 0) - (before[operation] ?? 0)]));
  // One request per block: the overview, the series, the goals, the three cards. The list of dimensions has no dates.
  expect(asked).toEqual({ getOverviewReport: 1, getTimeseriesReport: 1, getGoalsReport: 1, getBreakdownReport: 3, listDimensions: 0 });
  const ranges = (await datedRequests(page)).slice(Object.values(before).reduce((sum, count) => sum + count, 0) - (before.listDimensions ?? 0));
  expect(ranges.length).toBe(6);
  expect(ranges.every((range) => range.from === "2026-11-16" && range.to === "2026-12-16"), JSON.stringify(ranges)).toBe(true);
  // Not remounted: the marked node is still the focused one, and its details are open.
  await expect(page.locator("[data-e2e-focused]")).toBeFocused();
  await expect(values).toHaveJSProperty("open", true);
  await expect(page.getByRole("status", { name: /^Загрузка/ })).toHaveCount(0);
});

test("a failed block at midnight keeps its failure on screen, asks once for the new dates, then has the normal repeat budget", async ({ page, context, baseURL }) => {
  await startPageClock(page, new Date("2026-12-15T21:59:55Z"));
  // Retry-After: 15 is above the transport's cap: each request the mock counts is one cycle of the screen.
  await answerReportsWith(context, baseURL, "local-temporarily-unavailable-long-wait");
  await page.goto(`${BASE}/reports/browser`);
  const failure = page.getByRole("alert").filter({ hasText: "Временно недоступно" });
  await expect(failure).toBeVisible();
  await expect(period(page)).toHaveText(periodText("2026-11-15", "2026-12-15"));
  await failure.evaluate((node) => { node.setAttribute("data-e2e-first-alert", ""); });
  const breakdowns = async () => (await requestCounts(page)).getBreakdownReport ?? 0;
  expect(await breakdowns()).toBe(1);

  // Midnight at +5 s, before the screen's own repeat at +15 s.
  await page.clock.runFor(5_000);
  await page.clock.runFor(1_000);
  await expect(period(page)).toHaveText(periodText("2026-11-16", "2026-12-16"));
  expect(await breakdowns()).toBe(2);
  expect((await datedRequests(page)).map((range) => range.to)).toEqual(["2026-12-15", "2026-12-16"]);
  await expect(page.getByRole("status", { name: "Загрузка отчёта" })).toHaveCount(0);
  await expect(page.locator("[data-e2e-first-alert]")).toHaveText("Временно недоступно");
  await expect(failure).toHaveCount(1);
  // The framework's route announcer is an empty alert: only the ones that say something count.
  await expect(page.getByRole("alert").filter({ hasText: /\S/ })).toHaveCount(1);

  // The new dates have the usual budget: three automatic repeats and no more.
  for (let elapsed = 5; elapsed <= 600; elapsed += 5) {
    await page.clock.runFor(5_000);
    await expect(page.getByRole("status", { name: "Загрузка отчёта" }), `skeleton at +${elapsed} s`).toHaveCount(0);
  }
  expect(await breakdowns()).toBe(1 + 1 + 3);
});
