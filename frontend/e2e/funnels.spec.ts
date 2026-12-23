import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

import { selectTheme } from "./helpers/theme";
import { startPageClock } from "./helpers/page-clock";

/**
 * «Воронки» on the mock build (4-02 S7), opened by URL (the sidebar link came
 * in S10): a funnel is created from three steps, its order and window are
 * changed from the keyboard, its report shows who reached each step, and it is
 * deleted. axe finds nothing at any impact in the editor and on the report.
 */

const ORG = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const FUNNELS = `/o/${ORG}/p/${PROJECT}/funnels`;
const THREE_STEPS = `${FUNNELS}/fnl_01j3tw4000e008000000001w02`;
const WCAG_AA = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];

const list = (page: Page) => page.getByRole("region", { name: "Воронки проекта" });
const report = (page: Page) => page.getByRole("region", { name: "Отчёт воронки" });
const steps = (page: Page) => report(page).getByRole("table", { name: "Шаги воронки" });
const editor = (page: Page) => page.getByRole("form");

/** Focus a control and press it from the keyboard. */
async function press(page: Page, role: "button" | "link", name: string, scope = page.locator("body")): Promise<void> {
  await scope.getByRole(role, { name, exact: true }).focus();
  await page.keyboard.press("Enter");
}

async function typeInto(page: Page, label: string, text: string): Promise<void> {
  await editor(page).getByLabel(label, { exact: true }).focus();
  await page.keyboard.type(text);
}

const violations = async (page: Page) => (await new AxeBuilder({ page }).withTags(WCAG_AA).analyze()).violations
  .map((violation) => `${violation.id} (${violation.impact ?? "?"}): ${violation.nodes.map((node) => node.target.join(" ")).join(", ")}`);

test.beforeEach(async ({ page }) => { await startPageClock(page); });

test("create from three steps, change order and window, read the report, delete — from the keyboard", async ({ page }) => {
  await page.goto(FUNNELS);
  await expect(page.getByRole("heading", { level: 1, name: "Воронки" })).toBeVisible();
  await expect(list(page).getByRole("listitem")).toHaveCount(4);

  await press(page, "link", "Создать воронку", list(page));
  await expect(page.getByRole("heading", { level: 1, name: "Новая воронка" })).toBeVisible();
  await typeInto(page, "Название воронки", "Блог → подписка");
  await typeInto(page, "Путь страницы шага 1", "/blog");
  await press(page, "button", "Добавить шаг", editor(page));
  await editor(page).getByLabel("Условие шага 2").selectOption("event");
  await typeInto(page, "Имя события шага 2", "newsletter_subscribe");
  await typeInto(page, "Путь страницы шага 3", "/thanks");

  await press(page, "button", "Ниже — шаг 2", editor(page));
  await expect(editor(page).getByRole("button", { name: "Ниже — шаг 3" })).toBeDisabled();
  await expect(editor(page).getByRole("button", { name: "Выше — шаг 3" })).toBeFocused();
  await expect(editor(page).getByRole("status")).toHaveText("Шаг перемещён на место 3 из 3.");
  await editor(page).getByRole("radio", { name: "6 часов" }).focus();
  await page.keyboard.press("Space");
  await press(page, "button", "Создать воронку", editor(page));

  await expect(page.getByRole("heading", { level: 1, name: "Блог → подписка" })).toBeVisible();
  const rows = steps(page).getByRole("row");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1)).toContainText("Просмотр страницы /blog");
  await expect(rows.nth(2)).toContainText("Просмотр страницы /thanks");
  await expect(rows.nth(3)).toContainText("Событие newsletter_subscribe");
  await expect(report(page)).toContainText("Окно: 6 часов");
  await expect(report(page)).toContainText(/36\s% дошли до конца: 360 из 1\s000/);

  await press(page, "button", "Изменить");
  await press(page, "button", "Выше — шаг 3", editor(page));
  await editor(page).getByRole("radio", { name: "День" }).focus();
  await page.keyboard.press("Space");
  await press(page, "button", "Сохранить воронку", editor(page));
  await expect(editor(page)).toHaveCount(0);
  await expect(rows.nth(2)).toContainText("Событие newsletter_subscribe");
  await expect(report(page)).toContainText("Окно: день");

  await press(page, "button", "Удалить");
  const dialog = page.getByRole("dialog", { name: "Удалить воронку?" });
  await press(page, "button", "Удалить воронку", dialog);
  await expect(page.getByRole("heading", { level: 1, name: "Воронки" })).toBeVisible();
  await expect(list(page).getByRole("listitem")).toHaveCount(4);
  await expect(list(page).getByText("Блог → подписка")).toHaveCount(0);
});

test("a step from a server goal is refused at that step by the API", async ({ page }) => {
  await page.goto(`${FUNNELS}/new`);
  await typeInto(page, "Название воронки", "Оплата");
  await typeInto(page, "Путь страницы шага 1", "/pricing");
  await editor(page).getByLabel("Условие шага 2").selectOption("goal");
  await editor(page).getByLabel("Цель шага 2").selectOption({ label: "Оплата заказа (подтверждено сервером) · сервер" });
  await press(page, "button", "Создать воронку", editor(page));
  await expect(editor(page).getByText("Шаг воронки не может быть серверным событием.")).toBeVisible();
  await expect(editor(page).getByLabel("Цель шага 2")).toHaveAttribute("aria-invalid", "true");
});

test("320, tablet, 1280 and 200% text have no page overflow on the report and in the editor", async ({ page }) => {
  const fitsWidth = () => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
  for (const [width, height] of [[320, 720], [768, 1024], [1280, 800]] as const) {
    await page.setViewportSize({ width, height });
    await page.goto(THREE_STEPS);
    await expect(steps(page)).toBeVisible();
    expect(await fitsWidth(), `report ${width}`).toBe(true);
    await page.goto(`${FUNNELS}/new`);
    await expect(editor(page)).toBeVisible();
    expect(await fitsWidth(), `editor ${width}`).toBe(true);
  }
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(THREE_STEPS);
  await expect(steps(page)).toBeVisible();
  await page.evaluate(() => { document.documentElement.style.fontSize = "200%"; });
  expect(await fitsWidth(), "report 200%").toBe(true);
});

for (const theme of ["light", "dark"] as const) {
  test(`no accessibility violations of any impact in ${theme}, on the report, the list and in the editor`, async ({ page }) => {
    await page.goto(`/o/${ORG}/projects`);
    await selectTheme(page, theme);
    await page.goto(THREE_STEPS);
    await expect(steps(page)).toBeVisible();
    await expect(page.locator("html")).toHaveClass(new RegExp(`\\b${theme}\\b`));
    await page.waitForLoadState("networkidle");
    expect(await violations(page)).toEqual([]);
    await page.getByRole("button", { name: "Изменить" }).click();
    await editor(page).getByLabel("Условие шага 2").selectOption("goal");
    expect(await violations(page)).toEqual([]);
    await page.goto(FUNNELS);
    await expect(list(page).getByRole("listitem")).toHaveCount(4);
    await page.waitForLoadState("networkidle");
    expect(await violations(page)).toEqual([]);
  });
}
