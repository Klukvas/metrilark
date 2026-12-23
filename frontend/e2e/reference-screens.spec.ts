import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";

import { selectTheme } from "./helpers/theme";

const ORG = "org_01j3tw4000e00800000000005h";
/** The reference week of the overview fixtures: the period shown under the picker is the period of the data. */
const REFERENCE_WEEK = "from=2026-11-01&to=2026-11-07";
/** The fixtures' `now`: a countdown on a reference screen does not tick. */
const REFERENCE_NOW = new Date("2026-11-11T10:00:00Z");
const PROJECT = "prj_01j3tw4000e008000000000051";
/**
 * The portfolio counts presets on the browser's calendar (4-02 R12): Kyiv at
 * 23:30Z, where it is already the 12th while Los Angeles is on the 11th.
 */
const PORTFOLIO_TIMEZONE = "Europe/Kyiv";
const PORTFOLIO_NOW = new Date("2026-11-11T23:30:00Z");
const screens = [
  { id: "portfolio", path: `/o/${ORG}/projects?compare=previous_period`, ready: "Проекты" },
  { id: "overview", path: `/o/${ORG}/p/${PROJECT}/overview?${REFERENCE_WEEK}&compare=previous_period`, ready: "Обзор проекта" },
  { id: "integration", path: `/o/${ORG}/p/${PROJECT}/integration`, ready: "Подключение и диагностика" },
];
for (const screen of screens) test.describe(screen.id, () => {
  if (screen.id === "portfolio") test.use({ timezoneId: PORTFOLIO_TIMEZONE });
  for (const theme of ["light", "dark"] as const) {
    for (const viewport of [{ id: "desktop", width: 1440, height: 900 }, { id: "mobile", width: 390, height: 844 }]) {
      test(`${screen.id} ${theme} ${viewport.id}: visual baseline and accessibility`, async ({ page }) => {
        if (screen.id === "portfolio") await page.clock.setFixedTime(PORTFOLIO_NOW);
        // The connection screen shows check times and «ждём событие до»: on the fixtures' clock (4-03 S7).
        if (screen.id === "integration") await page.clock.setFixedTime(REFERENCE_NOW);
        await page.goto(screen.path);
        await selectTheme(page, theme);
        await page.setViewportSize(viewport);
        await expect(page.getByRole("heading", { name: screen.ready, exact: true })).toBeVisible();
        await expect(page.getByRole("status", { name: /^Загрузка/ })).toHaveCount(0);
        await page.evaluate(() => document.fonts.ready);
        await expect(page.locator("html")).toHaveClass(new RegExp(theme));
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
        if (screen.id === "overview" && viewport.id === "mobile") {
          const label = page.locator(".chart-axis").first();
          const physicalFontSize = await label.evaluate((element) => {
            const fontSize = Number.parseFloat(getComputedStyle(element).fontSize);
            return element instanceof SVGGraphicsElement ? fontSize * (element.getScreenCTM()?.a ?? 1) : fontSize;
          });
          expect(physicalFontSize).toBeGreaterThanOrEqual(12);
        }
        await expect(page).toHaveScreenshot(`${screen.id}-${theme}-${viewport.id}.png`, { fullPage: true });
        const results = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21aa", "wcag22aa"]).analyze();
        // No violation of any impact: the overview (D12), the portfolio (4-02 S4) and the connection screen (4-03 S7).
        expect(results.violations.map((issue) => `${issue.id} (${issue.impact ?? "?"}): ${issue.nodes.map((node) => node.target.join(" ")).join(", ")}`)).toEqual([]);
      });
    }
  }
});

test("partial failure preserves successful blocks and retries only the failed request", async ({ page, context }) => {
  await page.clock.setFixedTime(REFERENCE_NOW);
  await context.addCookies([{ name: "mlk_reference", value: "partial", url: "http://localhost:3107" }]);
  await page.goto(screens[1]?.path ?? "/");
  await expect(page.getByText("Сравнение с прошлым периодом: данные временно недоступны.")).toBeVisible();
  await expect(page.getByTestId("metric-chart")).toBeVisible();
  const failed = page.getByRole("region", { name: "Страницы" });
  await expect(failed.getByRole("alert")).toHaveText("Временно недоступно");
  await expect(page).toHaveScreenshot("overview-partial-light-desktop.png", { fullPage: true });
  await context.addCookies([{ name: "mlk_reference", value: "standard", url: "http://localhost:3107" }]);
  // Retry-After: 60 of the failed block has passed.
  await page.clock.setFixedTime(new Date(REFERENCE_NOW.getTime() + 61_000));
  await failed.getByRole("button", { name: "Повторить", exact: true }).click();
  await expect(failed.getByRole("table")).toBeVisible();
  await expect(page.getByText("Сравнение с прошлым периодом: данные временно недоступны.")).toBeVisible();
});

/** The status headings of the connection screen (4-03 S5, `STATUS_TEXT`). */
const STATUS_TITLES = {
  not_checked: "Проверок ещё не было", not_detected: "События проверки не обнаружены", accepted: "События принимаются",
  processing_delayed: "Обработка задержана", rejected: "События отклонены", no_traffic: "Нет событий за 24 часа",
  check_unavailable: "Проверка сейчас недоступна",
} as const;

test("seven diagnostics statuses, gaps, zero baseline and full errors", async ({ page, context }) => {
  for (const [status, title] of Object.entries(STATUS_TITLES)) {
    await context.addCookies([{ name: "mlk_reference", value: status, url: "http://localhost:3107" }]);
    await page.goto(screens[2]?.path ?? "/");
    await expect(page.getByRole("heading", { name: title, exact: true, level: 2 })).toBeVisible();
    await expect(page.getByRole("heading", { name: "За 24 часа", exact: true })).toBeVisible();
    await expect(page.getByRole("heading", { name: "Проверка подключения", exact: true })).toBeVisible();
    if (status === "rejected" || status === "check_unavailable") {
      await expect(page).toHaveScreenshot(`integration-${status === "rejected" ? "rejected" : "unavailable"}-light-desktop.png`, { fullPage: true });
    }
  }
  await context.addCookies([{ name: "mlk_reference", value: "gaps", url: "http://localhost:3107" }]);
  await page.goto(screens[1]?.path ?? "/");
  // What the user sees with the exact-values table folded: the legend line under the chart and the hatched interval label in it.
  const dynamics = page.getByRole("region", { name: "Динамика" });
  await expect(dynamics.getByText(/Данные недоступны: событий за эти интервалы нет, это не ноль/)).toBeVisible();
  await expect(dynamics.locator("svg text", { hasText: "Данные недоступны" }).first()).toBeVisible();
  // The reference image shows the table rows too, so the folded disclosure (UI audit row 9) is opened first, as a user would.
  await dynamics.getByText("Точные значения", { exact: true }).click();
  await expect(dynamics.getByRole("cell", { name: "Данные недоступны", exact: true }).first()).toBeVisible();
  // Opening the disclosure scrolled the page to the table; a full-page shot taken there catches the sticky sidebar mid-page.
  await page.evaluate(() => window.scrollTo(0, 0));
  await expect.poll(() => page.evaluate(() => window.scrollY)).toBe(0);
  await expect(page).toHaveScreenshot("overview-gaps-light-desktop.png", { fullPage: true });
  await context.addCookies([{ name: "mlk_reference", value: "zero", url: "http://localhost:3107" }]);
  await page.goto(screens[1]?.path ?? "/");
  // A 200 of zeros is «Пусто» (stage-4-screens.md): one explanation instead of a table of zeros in every block, never an error.
  const empty = page.getByRole("region", { name: "Нет данных за период" });
  await expect(empty.getByRole("heading", { name: "Нет данных за период", level: 2 })).toBeVisible();
  await expect(empty.getByText(/события не приходили/)).toBeVisible();
  await expect(empty.getByRole("link", { name: "Проверить подключение" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Показатели" })).toHaveCount(0);
  await expect(page.getByRole("region", { name: "Динамика" })).toHaveCount(0);
  await expect(page.getByRole("main").getByRole("alert")).toHaveCount(0);
  await expect(page).toHaveScreenshot("overview-zero-light-desktop.png", { fullPage: true });
  await context.addCookies([{ name: "mlk_reference", value: "error", url: "http://localhost:3107" }]);
  // The portfolio's error has its own test on the browser's calendar below.
  for (const screen of screens.filter((item) => item.id !== "portfolio")) {
    await page.goto(screen.path);
    // GET retries wait the default 1s plus jitter; allow their full sequence and amd64 rendering overhead.
    await expect(page.getByRole("alert").filter({ hasText: /Не удалось загрузить данные|Отчёты временно недоступны|Временно недоступно/ }).first()).toBeVisible({ timeout: 15_000 });
  }
});

test.describe("portfolio error", () => {
  test.use({ timezoneId: PORTFOLIO_TIMEZONE });
  test("the portfolio is one request: its failure is «Ошибка сервера», never a table of zeros", async ({ page, context }) => {
    await page.clock.setFixedTime(PORTFOLIO_NOW);
    await context.addCookies([{ name: "mlk_reference", value: "error", url: "http://localhost:3107" }]);
    await page.goto(`/o/${ORG}/projects`);
    await expect(page.getByRole("alert").filter({ hasText: "Ошибка сервера" })).toBeVisible();
    await expect(page.getByRole("table")).toHaveCount(0);
    await expect(page).toHaveScreenshot("portfolio-error-light-desktop.png", { fullPage: true });
  });
});

/** Each screen in its own context, so the portfolio gets the browser calendar of its baselines (R12). */
for (const screen of screens) test.describe(`${screen.id} overflow`, () => {
  if (screen.id === "portfolio") test.use({ timezoneId: PORTFOLIO_TIMEZONE });
  test(`${screen.id}: 320, tablet, 1280 and 200% text have no page overflow`, async ({ page }) => {
    if (screen.id === "portfolio") await page.clock.setFixedTime(PORTFOLIO_NOW);
    for (const [width, height] of [[320, 720], [768, 1024], [1280, 800]]) {
      await page.setViewportSize({ width: width ?? 320, height: height ?? 720 });
      await page.goto(screen.path);
      await expect(page.getByRole("status", { name: /^Загрузка/ })).toHaveCount(0);
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), `${screen.id} ${width}`).toBe(true);
    }
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto(screen.path);
    await expect(page.getByRole("status", { name: /^Загрузка/ })).toHaveCount(0);
    // Manrope loads with display: swap; measuring before it arrives would test the narrower fallback face.
    await page.evaluate(() => document.fonts.ready);
    await page.evaluate(() => { document.documentElement.style.fontSize = "200%"; });
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), `${screen.id} 200%`).toBe(true);
  });
});
