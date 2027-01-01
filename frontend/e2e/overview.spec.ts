import { expect, test, type Page } from "@playwright/test";

import { BASE, reportRequests } from "./helpers/report-mock";
import { startPageClock } from "./helpers/page-clock";

/**
 * The assembled overview on the mock build (4-01 S10): the keyboard reaches
 * period, chips, KPI, the chart's interval and its values, and the cards; a KPI
 * picks the chart's metric; a value in a card becomes a chip; «Все» opens the
 * detailed report and Back returns to the same overview. Axe at any impact runs
 * in reference-screens.spec.ts on the same screen.
 */

const OVERVIEW = `${BASE}/overview`;
const chips = (page: Page) => page.getByRole("list", { name: "Применённые фильтры" });
const card = (page: Page, name: string) => page.getByRole("region", { name, exact: true });

async function openOverview(page: Page, query = ""): Promise<void> {
  await page.goto(`${OVERVIEW}${query}`);
  await expect(page.getByRole("heading", { level: 1, name: "Обзор проекта" })).toBeVisible();
  await expect(page.getByRole("status", { name: /^Загрузка/ })).toHaveCount(0);
}

/**
 * Every block has its answer on screen: the KPI, the chart's values and the three
 * cards. `openOverview` alone is not enough, a skeleton can be absent only because
 * the blocks have not started to ask yet (they wait for the project's time zone),
 * so a counter read right after it may still be zero.
 */
async function expectEveryBlockLoaded(page: Page): Promise<void> {
  await expect(page.getByRole("region", { name: "Показатели" }).getByRole("button", { name: "Визиты" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Динамика" }).locator("details").filter({ hasText: "Точные значения" })).toBeVisible();
  for (const name of ["Источники", "Страницы", "Устройства"]) await expect(card(page, name).getByRole("table")).toBeVisible();
}

/** What has focus, as one comparable line. */
async function focusedLabel(page: Page): Promise<string> {
  return page.evaluate(() => {
    const element = document.activeElement;
    if (element === null) return "";
    const group = element.closest("[aria-label]")?.getAttribute("aria-label") ?? "";
    return `${element.tagName}|${element.getAttribute("aria-label") ?? element.textContent?.trim() ?? ""}|${group}`;
  });
}

test.beforeEach(async ({ page }) => { await startPageClock(page); });

test("opens on 31 days and asks for the overview, the series and only the active tab of each card (D1, D14)", async ({ page }) => {
  await openOverview(page);
  await expect(page.getByRole("group", { name: "Готовые периоды" }).getByRole("button", { name: "31 день" })).toHaveAttribute("aria-pressed", "true");
  await expectEveryBlockLoaded(page);
  expect(await reportRequests(page, "getOverviewReport")).toBe(1);
  expect(await reportRequests(page, "getTimeseriesReport")).toBe(1);
  expect(await reportRequests(page, "getBreakdownReport")).toBe(3);

  await card(page, "Источники").getByRole("tab", { name: "Кампании" }).click();
  await expect(card(page, "Источники").getByRole("tab", { name: "Кампании" })).toHaveAttribute("aria-selected", "true");
  await expect(card(page, "Источники").getByRole("table")).toBeVisible();
  expect(await reportRequests(page, "getBreakdownReport")).toBe(4);
  // Arrow keys move between tabs and select them.
  await page.keyboard.press("ArrowRight");
  await expect(card(page, "Источники").getByRole("tab", { name: "UTM-источники" })).toBeFocused();
  await expect(card(page, "Источники").getByRole("tab", { name: "UTM-источники" })).toHaveAttribute("aria-selected", "true");
});

test("the keyboard reaches period, chips, KPI, interval, the chart's values and the cards in order", async ({ page }) => {
  await openOverview(page, "?filter=os%3Ais%3AWindows");
  await page.getByRole("button", { name: /^Проект:/ }).focus();
  const order: string[] = [];
  for (let step = 0; step < 120; step += 1) {
    await page.keyboard.press("Tab");
    const label = await focusedLabel(page);
    order.push(label);
    if (label.startsWith("BUTTON|Источники|Источники")) break;
  }
  const indexOf = (pattern: RegExp) => order.findIndex((label) => pattern.test(label));
  const stops = [
    indexOf(/^BUTTON\|31 день\|Готовые периоды$/),
    indexOf(/^BUTTON\|Изменить фильтр: ОС равно Windows\|/),
    indexOf(/^BUTTON\|Просмотры\|Показатели$/),
    indexOf(/^BUTTON\|По дням\|Интервал графика$/),
    indexOf(/^SUMMARY\|Точные значения\|/),
    indexOf(/^BUTTON\|Источники\|Источники$/),
  ];
  expect(stops.every((index) => index >= 0), order.join("\n")).toBe(true);
  expect([...stops].sort((left, right) => left - right), order.join("\n")).toEqual(stops);

  // The values table is folded by default and opens and closes from the keyboard.
  const values = page.getByRole("region", { name: "Динамика" }).locator("details").filter({ hasText: "Точные значения" });
  await expect(values).not.toHaveAttribute("open", "");
  await values.locator("summary").focus();
  await page.keyboard.press("Enter");
  await expect(values).toHaveAttribute("open", "");
  await expect(values.getByRole("table")).toBeVisible();
  await page.keyboard.press("Enter");
  await expect(values).not.toHaveAttribute("open", "");
});

test("a KPI picks the chart's metric through the URL", async ({ page }) => {
  await openOverview(page);
  const chart = page.getByRole("region", { name: "Динамика" });
  // The exact-values table is folded by default (UI audit row 9).
  const openValues = async () => {
    const values = chart.locator("details");
    if ((await values.getAttribute("open")) === null) await values.locator("summary").click();
  };
  await openValues();
  await expect(chart.getByRole("columnheader", { name: "Просмотры" })).toBeVisible();

  await page.getByRole("list", { name: "Показатели" }).getByRole("button", { name: "Визиты" }).click();
  await expect(page).toHaveURL(/[?&]metric=visits(?:&|$)/);
  await expect(page.getByRole("list", { name: "Показатели" }).getByRole("button", { name: "Визиты" })).toHaveAttribute("aria-pressed", "true");
  await openValues();
  await expect(chart.getByRole("columnheader", { name: "Визиты" })).toBeVisible();
  await expect(chart.getByRole("img")).toHaveAccessibleName(/^Визиты/);

  await page.goBack();
  await openValues();
  await expect(chart.getByRole("columnheader", { name: "Просмотры" })).toBeVisible();
});

test("switching the chart to hours first asks for a range estimate, then puts the interval into the URL", async ({ page }) => {
  await openOverview(page);
  expect(await reportRequests(page, "getRangeEstimate")).toBe(0);
  await page.getByRole("group", { name: "Интервал графика" }).getByRole("button", { name: "По часам" }).click();
  await expect(page).toHaveURL(/[?&]interval=hour(?:&|$)/);
  expect(await reportRequests(page, "getRangeEstimate")).toBe(1);
});

test("a value in a card becomes a chip", async ({ page }) => {
  await openOverview(page);
  await card(page, "Источники").getByRole("table").getByRole("button", { name: "GitHub", exact: true }).click();
  await expect(page).toHaveURL(/[?&]filter=referrer_source%3Ais%3AGitHub(?:&|$)/);
  await expect(chips(page)).toContainText("Источник равно GitHub");
  // «Прямые заходы» is no value to filter by (D15).
  await expect(card(page, "Источники").getByRole("rowheader", { name: "Прямые заходы" }).getByRole("button")).toHaveCount(0);
});

test("«Все» opens the detailed report in the same context, and Back returns to the same overview", async ({ page }) => {
  await openOverview(page, "?compare=previous_period&filter=os%3Ais%3AWindows");
  const overviewUrl = page.url();
  await card(page, "Устройства").getByRole("tab", { name: "Браузеры" }).click();
  await card(page, "Устройства").getByRole("link", { name: "Все — Браузеры" }).click();
  await expect(page).toHaveURL(new RegExp(`${BASE}/reports/browser\\?compare=previous_period&filter=os%3Ais%3AWindows$`));
  await expect(page.getByRole("heading", { level: 1, name: "Браузер" })).toBeVisible();
  await expect(chips(page)).toContainText("ОС равно Windows");

  await page.goBack();
  expect(page.url()).toBe(overviewUrl);
  await expect(page.getByRole("heading", { level: 1, name: "Обзор проекта" })).toBeVisible();
  await expect(chips(page)).toContainText("ОС равно Windows");
  await expect(page.getByRole("checkbox", { name: "Сравнить с прошлым периодом" })).toBeChecked();
});
