import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../e2e-shared/hostile-strings";
import { selectTheme } from "./helpers/theme";
import { startPageClock } from "./helpers/page-clock";

/**
 * The detailed report `…/reports/[dimension]` on the mock build (4-01 S8):
 * opened by URL, a value becomes a filter chip, chips and search live in the
 * URL so Back/Forward restore them, the keyboard reaches period, chips, search
 * and table in that order, and axe finds nothing at any impact (D12).
 */

const ORG = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const BASE = `/o/${ORG}/p/${PROJECT}`;
const BROWSERS = `${BASE}/reports/browser`;
const WCAG_AA = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];

/** The rows of the value table; the browser fixture has five, the last one without a value. */
async function openBrowsers(page: Page, query = ""): Promise<void> {
  await page.goto(`${BROWSERS}${query}`);
  await expect(page.getByRole("heading", { level: 1, name: "Браузер" })).toBeVisible();
  await expect(page.getByRole("table").getByRole("rowheader")).not.toHaveCount(0);
}

const valueButton = (page: Page, value: string) => page.getByRole("table").getByRole("button", { name: value, exact: true });
const chips = (page: Page) => page.getByRole("list", { name: "Применённые фильтры" });

test.beforeEach(async ({ page }) => { await startPageClock(page); });

test("a click on a value adds a chip, removing it clears the URL, and Back/Forward restore both", async ({ page }) => {
  await openBrowsers(page);
  await expect(page.getByRole("table").getByRole("rowheader")).toHaveCount(5);
  // No value means «Не указано», which is not a filter.
  await expect(page.getByRole("rowheader", { name: "Не указано" }).getByRole("button")).toHaveCount(0);

  await valueButton(page, "Chrome").click();
  await expect(page).toHaveURL(/\?filter=browser%3Ais%3AChrome$/);
  await expect(chips(page)).toContainText("Браузер равно Chrome");

  await page.getByRole("button", { name: "Удалить фильтр: Браузер равно Chrome" }).click();
  await expect(page).toHaveURL(new RegExp(`${BROWSERS}$`));
  await expect(chips(page)).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Добавить фильтр" })).toBeFocused();

  await page.goBack();
  await expect(page).toHaveURL(/\?filter=browser%3Ais%3AChrome$/);
  await expect(chips(page)).toContainText("Браузер равно Chrome");
  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`${BROWSERS}$`));
  await expect(chips(page)).toHaveCount(0);
  await page.goForward();
  await expect(chips(page)).toContainText("Браузер равно Chrome");
});

test("search goes to the URL after typing, narrows the rows and comes back with Back/Forward; the overview link drops it", async ({ page }) => {
  await openBrowsers(page, "?filter=os%3Ais%3AWindows");
  const search = page.getByRole("searchbox", { name: "Поиск по значениям" });
  await search.fill("chrome");
  await expect(page).toHaveURL(/\?filter=os%3Ais%3AWindows&search=chrome$/);
  await expect(page.getByRole("table").getByRole("rowheader")).toHaveCount(2);
  await expect(page.getByRole("link", { name: "Назад к обзору" })).toHaveAttribute("href", `${BASE}/overview?filter=os%3Ais%3AWindows`);

  await page.goBack();
  await expect(page).toHaveURL(/\?filter=os%3Ais%3AWindows$/);
  await expect(search).toHaveValue("");
  await expect(page.getByRole("table").getByRole("rowheader")).toHaveCount(5);
  await page.goForward();
  await expect(search).toHaveValue("chrome");

  await search.fill("no-such-browser");
  await expect(page.getByText("Ничего не найдено")).toBeVisible();
  await page.getByRole("button", { name: "Очистить поиск" }).click();
  await expect(search).toHaveValue("");
  await expect(page).toHaveURL(/\?filter=os%3Ais%3AWindows$/);
});

test("the report says which period it was built for and how fresh it is, and the sidebar keeps «Обзор» as the section", async ({ page }) => {
  await openBrowsers(page, "?from=2026-11-01&to=2026-11-07");
  const values = page.getByRole("region", { name: "Значения" });
  await expect(page.getByRole("button", { name: /^Свои даты: 1–7\sнояб\.\s2026$/ })).toBeVisible();
  await expect(values.getByText(/^.+ · Период (?:ещё не )?закрыт · данные до /)).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Разделы" }).getByRole("link", { name: "Обзор" })).toHaveAttribute("aria-current", "true");
});

test("one search is one history entry: values sent while typing replace it, Back leaves the search at once", async ({ page }) => {
  await openBrowsers(page);
  const search = page.getByRole("searchbox", { name: "Поиск по значениям" });
  // Slower than the 300 ms delay: every intermediate value reaches the URL.
  await search.pressSequentially("chr", { delay: 450 });
  await expect(page).toHaveURL(/\?search=chr$/);
  await expect(page.getByRole("table").getByRole("rowheader")).toHaveCount(2);

  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`${BROWSERS}$`));
  await expect(search).toHaveValue("");
  await expect(page.getByRole("table").getByRole("rowheader")).toHaveCount(5);
});

/** What has focus, as one comparable line. */
async function focusedLabel(page: Page): Promise<string> {
  return page.evaluate(() => {
    const element = document.activeElement;
    if (element === null) return "";
    const group = element.closest("[aria-label]")?.getAttribute("aria-label") ?? "";
    return `${element.tagName}|${element.getAttribute("aria-label") ?? element.textContent?.trim() ?? ""}|${group}`;
  });
}

test("the keyboard reaches period, chips, search and table in order, and Enter on a value adds its filter", async ({ page }) => {
  await openBrowsers(page, "?filter=os%3Ais%3AWindows");
  // From the first control of the context bar: the shell's own links come before it.
  await page.getByRole("button", { name: /^Проект:/ }).focus();
  const order: string[] = [];
  for (let step = 0; step < 60; step += 1) {
    await page.keyboard.press("Tab");
    const label = await focusedLabel(page);
    order.push(label);
    if (label.startsWith("BUTTON|Firefox")) break;
  }
  const indexOf = (pattern: RegExp) => order.findIndex((label) => pattern.test(label));
  const stops = [
    indexOf(/^BUTTON\|31 день\|Готовые периоды$/),
    indexOf(/^BUTTON\|Изменить фильтр: ОС равно Windows\|/),
    indexOf(/^INPUT\|.*\|Поиск по значениям$/),
    indexOf(/^DIV\|.*\|Таблица: Браузер$/),
    indexOf(/^BUTTON\|Firefox/),
  ];
  expect(stops.every((index) => index >= 0), order.join("\n")).toBe(true);
  expect([...stops].sort((left, right) => left - right), order.join("\n")).toEqual(stops);

  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/filter=browser%3Ais%3AFirefox&filter=os%3Ais%3AWindows$/);
  await expect(chips(page)).toContainText("Браузер равно Firefox");
});

test("a dimension the project does not list or cannot build is explained without a request; an unknown one is 404", async ({ page }) => {
  await page.goto(`${BASE}/reports/prop:session_hash`);
  await expect(page.getByText("Отчёт по этому ключу не строится: слишком много разных значений.")).toBeVisible();
  await page.goto(`${BASE}/reports/prop:no_such_key`);
  await expect(page.getByText("В этом проекте нет отчёта по этому измерению.")).toBeVisible();
  const requests = await page.evaluate(() => JSON.parse(sessionStorage.getItem("mlk_report_requests") ?? "{}") as Record<string, number>);
  expect(requests.getBreakdownReport).toBeUndefined();

  const missing = await page.goto(`${BASE}/reports/country`);
  expect(missing?.status()).toBe(404);
  await expect(page.getByText("Страница не найдена")).toBeVisible();
});

test("hostile values are shown literally and create nothing", async ({ page, context }) => {
  await context.addCookies([{ name: "mlk_report_data", value: "hostile", url: "http://localhost:3107" }]);
  await page.goto(`${BASE}/reports/utm_campaign`);
  const table = page.getByRole("table");
  // Markup as text, bidi and zero-width characters as their visible mark, in the order of the rows.
  await expect(table.getByRole("rowheader")).toContainText(HOSTILE_STRINGS.map((hostile) => hostile.visible));
  await expect(table.locator(HOSTILE_MARKUP_SELECTOR)).toHaveCount(0);
  await expect(table.locator("a")).toHaveCount(0);
});

for (const theme of ["light", "dark"] as const) {
  test(`no accessibility violations of any impact in ${theme} (D12)`, async ({ page }) => {
    await page.goto(`/o/${ORG}/projects`);
    await selectTheme(page, theme);
    await openBrowsers(page, "?filter=os%3Ais%3AWindows&compare=previous_period");
    await expect(page.locator("html")).toHaveClass(new RegExp(`\\b${theme}\\b`));
    await page.waitForLoadState("networkidle");
    const results = await new AxeBuilder({ page }).withTags(WCAG_AA).analyze();
    expect(results.violations.map((violation) => `${violation.id} (${violation.impact ?? "?"}): ${violation.nodes.map((node) => node.target.join(" ")).join(", ")}`)).toEqual([]);
  });
}
