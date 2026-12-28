import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

/** The signed-out zone of `/`: the start page and the sign-in dialog over it, in a real browser. */

const HEADLINE = "Аналитика сайтов и событий внутри приложений";
const dialogOf = (page: Page) => page.getByRole("dialog");
const pathOf = (page: Page) => `${new URL(page.url()).pathname}${new URL(page.url()).search}`;

test.beforeEach(async ({ context }) => {
  await context.addCookies([{ name: "mlk_mock_session", value: "none", url: "http://localhost:3107" }]);
});

test("a signed-out visitor stays on `/` and opens the dialog from it", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByRole("heading", { level: 1, name: HEADLINE })).toBeVisible();
  const link = page.getByRole("main").getByRole("link", { name: "Регистрация", exact: true }).first();
  await link.click();
  await expect(page).toHaveURL(/\/register$/);
  await expect(dialogOf(page).getByRole("tab", { name: "Регистрация", selected: true })).toBeVisible();
  await expect(page.getByLabel("Email", { exact: true })).toBeFocused();
  await dialogOf(page).getByRole("tab", { name: "Вход", exact: true }).click();
  await expect(page).toHaveURL(/\/login$/);
  await page.keyboard.press("Escape");
  await expect(dialogOf(page)).toHaveCount(0);
  await expect(page).toHaveURL(/\/$/);
  await expect(link).toBeFocused();
});

test("the browser's Back closes the dialog and Forward opens it again", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("banner").getByRole("link", { name: "Войти", exact: true }).click();
  await expect(dialogOf(page)).toBeVisible();
  await expect(page).toHaveURL(/\/login$/);
  await page.goBack();
  await expect(dialogOf(page)).toHaveCount(0);
  await expect(page.getByRole("heading", { level: 1, name: HEADLINE })).toBeVisible();
  await page.goForward();
  await expect(dialogOf(page)).toBeVisible();
  await dialogOf(page).getByRole("button", { name: "Закрыть", exact: true }).click();
  await expect(page).toHaveURL(/\/$/);
});

test("Back pressed in the same moment the dialog opens closes it and stays on the site", async ({ page }) => {
  await page.goto("/");
  const link = page.getByRole("banner").getByRole("link", { name: "Войти", exact: true });
  await expect(link).toBeVisible();
  await link.evaluate((element: HTMLElement) => { element.click(); window.history.back(); });
  await expect(page).toHaveURL(/\/$/);
  await expect(dialogOf(page)).toHaveCount(0);
  await expect(page.getByRole("heading", { level: 1, name: HEADLINE })).toBeVisible();
});

test("a double click on «Войти» leaves a dialog that closes at once, and so does every next one", async ({ page }) => {
  await page.goto("/");
  const link = page.getByRole("banner").getByRole("link", { name: "Войти", exact: true });
  await expect(link).toBeVisible();
  // Both clicks reach the link, before the dialog covers it.
  await link.evaluate((element: HTMLElement) => { element.click(); element.click(); });
  const closings = [
    () => page.keyboard.press("Escape"),
    () => dialogOf(page).getByRole("button", { name: "Закрыть", exact: true }).click(),
    () => page.mouse.click(5, 300),
  ];
  for (const [index, close] of closings.entries()) {
    if (index > 0) await link.click();
    await expect(dialogOf(page)).toBeVisible();
    await close();
    await expect(dialogOf(page)).toHaveCount(0);
    await expect(page).toHaveURL(/\/$/);
  }
});

test("a link to a part of the page scrolls there, and the dialog still opens, closes and follows Back from it", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/");
  await page.getByRole("banner").getByRole("link", { name: "Приватность", exact: true }).click();
  await expect(page).toHaveURL(/\/#privacy$/);
  const heading = page.getByRole("heading", { level: 2, name: "Что остаётся от визита" });
  await expect(heading).toBeInViewport();
  await expect(heading).toBeFocused();
  const scrolled = await page.evaluate(() => window.scrollY);
  expect(scrolled).toBeGreaterThan(900);
  await page.getByRole("main").getByRole("link", { name: "Регистрация", exact: true }).last().click();
  await expect(page).toHaveURL(/\/register$/);
  await expect(dialogOf(page)).toBeVisible();
  await page.goBack();
  await expect(dialogOf(page)).toHaveCount(0);
  await expect(page).toHaveURL(/\/#privacy$/);
  await page.goForward();
  await expect(dialogOf(page)).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialogOf(page)).toHaveCount(0);
  await expect(page).toHaveURL(/\/#privacy$/);
  await page.goBack();
  await expect(page).toHaveURL(/\/$/);
});

test("an address with a part of the page opens at that part", async ({ page }) => {
  await page.goto("/#connect");
  await expect(page.getByRole("heading", { level: 2, name: "Как подключить сайт" })).toBeInViewport();
});

for (const width of [1440, 768, 390]) {
  test(`the start page fits ${width} px and its pictures hold nothing to focus`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await page.goto("/");
    await expect(page.getByRole("heading", { level: 1, name: HEADLINE })).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width);
    expect(await page.locator("figure > div:not([inert])").count()).toBe(0);
    for (const control of await page.locator("header a:visible, main a:visible, footer a:visible").all()) {
      expect((await control.boundingBox())?.height, await control.innerText()).toBeGreaterThanOrEqual(44);
    }
  });
}

test("the 404 page is white without a session", async ({ page }) => {
  await page.goto("/no-such-page");
  await expect(page.getByRole("heading", { name: "Страница не найдена" })).toBeVisible();
  await expect(page.locator("html")).toHaveCSS("background-color", "rgb(255, 255, 255)");
});

test("a deep link keeps ?next= across the tabs; the backdrop closes to `/`", async ({ page }) => {
  await page.goto("/login?next=%2Faccount");
  await dialogOf(page).getByRole("tab", { name: "Регистрация", exact: true }).click();
  await expect.poll(() => pathOf(page)).toBe("/register?next=%2Faccount");
  await expect(dialogOf(page).getByRole("tab", { name: "Регистрация", selected: true })).toBeVisible();
  await page.keyboard.press("ArrowLeft");
  await expect.poll(() => pathOf(page)).toBe("/login?next=%2Faccount");
  await page.mouse.click(5, 300);
  await expect(dialogOf(page)).toHaveCount(0);
  await expect.poll(() => pathOf(page)).toBe("/");
});

test("the focus never reaches the page behind the dialog, and that page does not scroll", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 500 });
  await page.goto("/login");
  await expect(page.getByLabel("Email", { exact: true })).toBeFocused();
  for (let step = 0; step < 12; step += 1) {
    await page.keyboard.press("Tab");
    // Between two rounds the focus may rest on the browser itself; the document then reports <body>.
    expect(await page.evaluate(() => document.activeElement === document.body || document.activeElement?.closest("dialog") !== null)).toBe(true);
  }
  await page.mouse.move(20, 300);
  await page.mouse.wheel(0, 400);
  await expect.poll(() => page.evaluate(() => window.scrollY)).toBe(0);
});

test("on a phone the dialog is a full-width sheet at the bottom with 44 px targets", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/login");
  await expect(dialogOf(page)).toBeVisible();
  const box = await dialogOf(page).boundingBox();
  expect(box?.x).toBe(0);
  expect(box?.width).toBe(390);
  expect((box?.y ?? 0) + (box?.height ?? 0)).toBe(844);
  for (const control of await dialogOf(page).locator("button, a, input").all()) {
    expect((await control.boundingBox())?.height, await control.innerText()).toBeGreaterThanOrEqual(44);
  }
});

for (const colorScheme of ["light", "dark"] as const) {
  test(`the start page has no serious accessibility violations in ${colorScheme}`, async ({ page }) => {
    await page.emulateMedia({ colorScheme });
    await page.goto("/");
    await expect(page.getByRole("heading", { level: 1, name: HEADLINE })).toBeVisible();
    const result = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21aa", "wcag22aa"]).analyze();
    expect(result.violations.filter((item) => item.impact === "serious" || item.impact === "critical")).toEqual([]);
  });
}
