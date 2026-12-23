import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

import { selectTheme } from "./helpers/theme";
import { startPageClock } from "./helpers/page-clock";

/**
 * «Цели» on the mock build (4-02 S6), opened by URL (the sidebar link comes in
 * S10): a goal is created, shows up in the report, is renamed, made primary and
 * deleted — every step from the keyboard — and axe finds nothing at any impact
 * on the screen and in the create dialog.
 */

const ORG = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const GOALS = `/o/${ORG}/p/${PROJECT}/goals`;
const WCAG_AA = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];

const report = (page: Page) => page.getByRole("region", { name: "Отчёт по целям" });
const list = (page: Page) => page.getByRole("region", { name: "Цели проекта" });
const browserGoals = (page: Page) => report(page).getByRole("table", { name: "Браузерные цели" });
const item = (page: Page, name: string) => list(page).getByRole("listitem").filter({ has: page.getByText(name, { exact: true }) });

async function openGoals(page: Page): Promise<void> {
  await page.goto(GOALS);
  await expect(page.getByRole("heading", { level: 1, name: "Цели" })).toBeVisible();
  await expect(browserGoals(page)).toBeVisible();
  await expect(list(page).getByRole("listitem")).toHaveCount(3);
}

/** Focus a control and press it from the keyboard. */
async function press(page: Page, name: string, scope = page.locator("body")): Promise<void> {
  await scope.getByRole("button", { name, exact: true }).focus();
  await page.keyboard.press("Enter");
}

test.beforeEach(async ({ page }) => { await startPageClock(page); });

test("create, see in the report, rename, make primary and delete a goal — all from the keyboard", async ({ page }) => {
  await openGoals(page);
  await expect(report(page).getByRole("table", { name: "Серверные цели" })).toContainText("подтверждено сервером");

  await press(page, "Создать цель", list(page));
  const dialog = page.getByRole("dialog", { name: "Новая цель" });
  // The modal focuses its first control, «Закрыть»; the name is the next stop.
  await expect(dialog.getByRole("button", { name: "Закрыть диалог" })).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(dialog.getByLabel("Название")).toBeFocused();
  await page.keyboard.type("Блог");
  await dialog.getByLabel("Путь страницы").focus();
  await page.keyboard.type("/blog");
  await page.keyboard.press("Enter");
  await expect(dialog).toHaveCount(0);
  await expect(browserGoals(page).getByRole("row", { name: /^Блог/ })).toContainText("Просмотр страницы /blog");
  await expect(item(page, "Блог")).toBeVisible();

  await press(page, "Переименовать цель Блог", list(page));
  const rename = page.getByRole("dialog", { name: "Переименовать цель" });
  await expect(rename.getByText("Условие цели не меняется. Чтобы изменить его, удалите цель и создайте новую.")).toBeVisible();
  await rename.getByLabel("Название").focus();
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.type("Блог компании");
  await page.keyboard.press("Enter");
  await expect(rename).toHaveCount(0);
  await expect(item(page, "Блог компании")).toBeVisible();
  await expect(browserGoals(page).getByRole("row", { name: /^Блог компании/ })).toBeVisible();

  await press(page, "Сделать основной цель Блог компании", list(page));
  await expect(item(page, "Блог компании").getByText("Основная цель", { exact: true })).toBeVisible();

  await press(page, "Удалить цель Блог компании", list(page));
  const remove = page.getByRole("dialog", { name: "Удалить цель?" });
  await expect(remove.getByText("Это основная цель проекта: основная цель будет снята.")).toBeVisible();
  await press(page, "Удалить цель", remove);
  await expect(remove).toHaveCount(0);
  await expect(item(page, "Блог компании")).toHaveCount(0);
  await expect(browserGoals(page).getByRole("row", { name: /^Блог компании/ })).toHaveCount(0);
});

test("the form refuses a path without «/» before sending anything", async ({ page }) => {
  await openGoals(page);
  await press(page, "Создать цель", list(page));
  const dialog = page.getByRole("dialog", { name: "Новая цель" });
  await dialog.getByLabel("Название").fill("Цены");
  await dialog.getByLabel("Путь страницы").fill("pricing");
  await press(page, "Создать цель", dialog);
  await expect(dialog.getByText("Путь начинается с «/», например /pricing.")).toBeVisible();
  await expect(dialog.getByLabel("Путь страницы")).toHaveAttribute("aria-invalid", "true");
});

test("320, tablet, 1280 and 200% text have no page overflow", async ({ page }) => {
  const fitsWidth = () => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
  for (const [width, height] of [[320, 720], [768, 1024], [1280, 800]] as const) {
    await page.setViewportSize({ width, height });
    await openGoals(page);
    expect(await fitsWidth(), `goals ${width}`).toBe(true);
  }
  await page.setViewportSize({ width: 390, height: 844 });
  await openGoals(page);
  await page.evaluate(() => { document.documentElement.style.fontSize = "200%"; });
  expect(await fitsWidth(), "goals 200%").toBe(true);
});

for (const theme of ["light", "dark"] as const) {
  test(`no accessibility violations of any impact in ${theme}, on the screen and in the create dialog`, async ({ page }) => {
    await page.goto(`/o/${ORG}/projects`);
    await selectTheme(page, theme);
    await page.goto(`${GOALS}?compare=previous_period`);
    await expect(browserGoals(page)).toBeVisible();
    await expect(page.locator("html")).toHaveClass(new RegExp(`\\b${theme}\\b`));
    await page.waitForLoadState("networkidle");
    const violations = async () => (await new AxeBuilder({ page }).withTags(WCAG_AA).analyze()).violations
      .map((violation) => `${violation.id} (${violation.impact ?? "?"}): ${violation.nodes.map((node) => node.target.join(" ")).join(", ")}`);
    expect(await violations()).toEqual([]);
    await press(page, "Создать цель", list(page));
    await page.getByRole("dialog", { name: "Новая цель" }).getByRole("radio", { name: "Событие" }).check();
    expect(await violations()).toEqual([]);
  });
}
