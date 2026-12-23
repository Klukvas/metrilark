import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

import { selectTheme } from "./helpers/theme";
import { startPageClock } from "./helpers/page-clock";

/**
 * «События» on the mock build (4-02 S5): opened by URL (the sidebar link comes
 * in S10), a name becomes a filter chip that Back/Forward restore, the keyboard
 * reaches period, search, table and names in order, a key's values open in the
 * detailed report with the chosen event, and axe finds nothing at any impact.
 */

const ORG = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const BASE = `/o/${ORG}/p/${PROJECT}`;
const EVENTS = `${BASE}/events`;
const WCAG_AA = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];

async function openEvents(page: Page, query = ""): Promise<void> {
  await page.goto(`${EVENTS}${query}`);
  await expect(page.getByRole("heading", { level: 1, name: "События" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Имена событий" }).getByRole("table").getByRole("rowheader")).not.toHaveCount(0);
}

const events = (page: Page) => page.getByRole("region", { name: "Имена событий" });
const nameButton = (page: Page, name: string) => events(page).getByRole("table").getByRole("button", { name, exact: true });
const chips = (page: Page) => page.getByRole("list", { name: "Применённые фильтры" });

test.beforeEach(async ({ page }) => { await startPageClock(page); });

test("the names come with their source and goals; a name outside the registry has no source", async ({ page }) => {
  await openEvents(page);
  const table = events(page).getByRole("table");
  await expect(table.getByRole("row", { name: /^signup/ })).toContainText("Браузер");
  await expect(table.getByRole("row", { name: /^signup/ })).toContainText("Регистрация");
  await expect(table.getByRole("row", { name: /^pageview/ })).toContainText("Просмотр страницы");
  await expect(table.getByRole("rowheader", { name: /^legacy_click/ })).toContainText("нет в реестре");
  await expect(page.getByRole("region", { name: "Свойства событий" }).getByText("Ждёт одобрения")).toBeVisible();
});

/** Where a name's text wraps: the characters each line of the rendered name ends with, but the last. */
async function lineEnds(page: Page, name: string): Promise<readonly string[]> {
  return nameButton(page, name).evaluate((button) => {
    const text = button.textContent ?? "";
    const walker = document.createTreeWalker(button, NodeFilter.SHOW_TEXT);
    const tops: { readonly character: string; readonly top: number }[] = [];
    for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
      for (let index = 0; index < (node.textContent ?? "").length; index += 1) {
        const range = document.createRange();
        range.setStart(node, index);
        range.setEnd(node, index + 1);
        tops.push({ character: node.textContent?.[index] ?? "", top: Math.round(range.getBoundingClientRect().top) });
      }
    }
    if (tops.map((item) => item.character).join("") !== text) throw new Error("the name's text nodes do not add up");
    return tops.flatMap((item, index) => (index > 0 && item.top > (tops[index - 1]?.top ?? item.top) ? [tops[index - 1]?.character ?? ""] : []));
  });
}

test("at 1280 px an event name wraps only after «_», «.» or «:», never inside a word (QA 4-02)", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openEvents(page);
  for (const name of ["legacy_click", "signup", "pageview"]) {
    const ends = await lineEnds(page, name);
    expect(ends.filter((character) => !["_", ".", ":"].includes(character)), name).toEqual([]);
  }
});

test("a click on a name adds a chip, Back/Forward restore it, and a key's values open for that event", async ({ page }) => {
  await openEvents(page);
  await nameButton(page, "signup").click();
  await expect(page).toHaveURL(/\/events\?filter=name%3Ais%3Asignup$/);
  await expect(chips(page)).toContainText("Событие равно signup");

  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`${EVENTS}$`));
  await expect(chips(page)).toHaveCount(0);
  await page.goForward();
  await expect(chips(page)).toContainText("Событие равно signup");

  const properties = page.getByRole("region", { name: "Свойства событий" });
  await expect(properties.getByText("Значения откроются для события «signup».")).toBeVisible();
  await properties.getByRole("link", { name: "Значения свойства plan" }).click();
  await expect(page).toHaveURL(/\/reports\/prop%3Aplan\?filter=name%3Ais%3Asignup$/);
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  await expect(chips(page)).toContainText("Событие равно signup");
  await page.goBack();
  await expect(page).toHaveURL(/\/events\?filter=name%3Ais%3Asignup$/);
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

test("the keyboard reaches period, search, table and names in order, and Enter on a name adds its filter", async ({ page }) => {
  await openEvents(page);
  await page.getByRole("button", { name: /^Проект:/ }).focus();
  const order: string[] = [];
  for (let step = 0; step < 60; step += 1) {
    await page.keyboard.press("Tab");
    const label = await focusedLabel(page);
    order.push(label);
    if (label.startsWith("BUTTON|signup")) break;
  }
  const indexOf = (pattern: RegExp) => order.findIndex((label) => pattern.test(label));
  const stops = [
    indexOf(/^BUTTON\|31 день\|Готовые периоды$/),
    indexOf(/^INPUT\|.*\|Поиск по значениям$/),
    indexOf(/^DIV\|.*\|Таблица: Событие$/),
    indexOf(/^BUTTON\|signup/),
  ];
  expect(stops.every((index) => index >= 0), order.join("\n")).toBe(true);
  expect([...stops].sort((left, right) => left - right), order.join("\n")).toEqual(stops);

  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/events\?filter=name%3Ais%3Asignup$/);
  await expect(chips(page)).toContainText("Событие равно signup");
});

test("320, tablet, 1280 and 200% text have no page overflow", async ({ page }) => {
  const fitsWidth = () => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
  for (const [width, height] of [[320, 720], [768, 1024], [1280, 800]] as const) {
    await page.setViewportSize({ width, height });
    await openEvents(page, "?filter=name%3Ais%3Asignup");
    await expect(page.getByRole("region", { name: "Свойства событий" }).getByText("Ждёт одобрения")).toBeVisible();
    expect(await fitsWidth(), `events ${width}`).toBe(true);
  }
  await page.setViewportSize({ width: 390, height: 844 });
  await openEvents(page, "?filter=name%3Ais%3Asignup");
  await page.evaluate(() => { document.documentElement.style.fontSize = "200%"; });
  expect(await fitsWidth(), "events 200%").toBe(true);
});

for (const theme of ["light", "dark"] as const) {
  test(`no accessibility violations of any impact in ${theme}`, async ({ page }) => {
    await page.goto(`/o/${ORG}/projects`);
    await selectTheme(page, theme);
    await openEvents(page, "?filter=name%3Ais%3Asignup&compare=previous_period");
    await expect(page.locator("html")).toHaveClass(new RegExp(`\\b${theme}\\b`));
    await expect(page.getByRole("region", { name: "Свойства событий" }).getByText("Ждёт одобрения")).toBeVisible();
    await page.waitForLoadState("networkidle");
    const results = await new AxeBuilder({ page }).withTags(WCAG_AA).analyze();
    expect(results.violations.map((violation) => `${violation.id} (${violation.impact ?? "?"}): ${violation.nodes.map((node) => node.target.join(" ")).join(", ")}`)).toEqual([]);
  });
}
