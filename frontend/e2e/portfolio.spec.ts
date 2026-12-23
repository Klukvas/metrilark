import { expect, test, type Page } from "@playwright/test";

import { ORG, reportRequests } from "./helpers/report-mock";

/**
 * The portfolio on the mock build (4-02 S4): presets on the browser's
 * calendar (Kyiv), chosen dates as they are, the environment, search and
 * order from the keyboard, the way into a project with the period, and Back.
 */

const PORTFOLIO = `/o/${ORG}/projects`;
/** Kyiv is on the 12th; Tokyo too, Los Angeles and UTC still on the 11th (R12). */
const KYIV_MIDNIGHT_PAST = new Date("2026-11-11T23:30:00Z");

test.use({ timezoneId: "Europe/Kyiv" });

const rowOf = (page: Page, name: RegExp) => page.getByRole("row").filter({ has: page.getByRole("rowheader", { name }) });

test("«Сегодня» is one request for the browser's day; each project reads it on its own clock", async ({ page }) => {
  await page.clock.setFixedTime(KYIV_MIDNIGHT_PAST);
  await page.goto(PORTFOLIO);
  await expect(page.getByText("Период: 6–12 нояб. 2026 по календарю браузера")).toBeVisible();
  await expect(rowOf(page, /^Блог Metrilark/)).toBeVisible();
  const before = await reportRequests(page, "getPortfolioReport");
  await page.getByRole("button", { name: "Сегодня", exact: true }).click();
  await expect(page).toHaveURL(/[?&]period=today(?:&|$)/);
  await expect(page.getByText("Период: 12 нояб. 2026 по календарю браузера")).toBeVisible();
  await expect(rowOf(page, /^Документация/)).toContainText("Сутки проекта ещё идут");
  await expect(rowOf(page, /^Интернет-магазин/)).toContainText("Сутки проекта ещё не начались");
  await expect(rowOf(page, /^Лендинг/)).toContainText("Сутки проекта ещё не начались");
  await expect(rowOf(page, /^Итого по проектам/)).toContainText("Итог неполный");
  await expect(rowOf(page, /^Итого по проектам/)).toContainText("Каждый проект — за эти даты по своему времени");
  expect(await reportRequests(page, "getPortfolioReport")).toBe(before + 1);
});

test("a preset whose day has not started anywhere shows the previous day, not an error", async ({ page, context, baseURL }) => {
  // Warsaw and Los Angeles are both on the 11th while Kyiv is already on the 12th.
  await page.clock.setFixedTime(new Date("2026-11-11T22:30:00Z"));
  await context.addCookies([{ name: "mlk_reference", value: "zero", url: baseURL ?? "http://localhost:3107" }]);
  await page.goto(`${PORTFOLIO}?period=today`);
  await expect(page.getByText("У ваших проектов этот день ещё не начался. Показаны предыдущие сутки: 11 нояб. 2026")).toBeVisible();
  await expect(rowOf(page, /^Портфолио дизайнера/)).toBeVisible();
  await expect(page.getByRole("main").getByRole("alert")).toHaveCount(0);
  expect(await reportRequests(page, "getPortfolioReport")).toBe(2);
});

test("chosen dates are sent as they are; future ones are refused without a shift", async ({ page }) => {
  await page.clock.setFixedTime(KYIV_MIDNIGHT_PAST);
  await page.goto(PORTFOLIO);
  await page.getByText("Свои даты", { exact: true }).click();
  const from = page.getByLabel("С", { exact: true });
  const to = page.getByLabel("По", { exact: true });
  await from.fill("2026-11-20");
  await to.fill("2026-11-01");
  const previousUrl = page.url();
  await page.getByRole("button", { name: "Применить даты" }).click();
  await expect(page.getByRole("alert").filter({ hasText: "Дата начала" })).toHaveText("Дата начала должна быть не позже даты окончания.");
  await expect(from).toHaveAttribute("aria-invalid", "true");
  await expect(to).toHaveAttribute("aria-describedby", /.+/);
  await expect(from).toBeFocused();
  await expect(from).toHaveValue("2026-11-20");
  await expect(to).toHaveValue("2026-11-01");
  expect(page.url()).toBe(previousUrl);
  await from.fill("2026-11-01");
  await to.fill("2026-11-07");
  await page.getByRole("button", { name: "Применить даты" }).click();
  await expect(page).toHaveURL(/from=2026-11-01&to=2026-11-07/);
  await expect(page.getByRole("alert").filter({ hasText: "Дата начала" })).toHaveCount(0);
  await expect(page.getByRole("table")).toContainText("Проекты за 1–7 нояб. 2026");
  await expect(rowOf(page, /^Итого по проектам/)).not.toContainText("Итог неполный");
  const before = await reportRequests(page, "getPortfolioReport");
  await page.goto(`${PORTFOLIO}?from=2026-11-20&to=2026-11-21`);
  await expect(page.getByText("Период ещё не начался", { exact: true })).toBeVisible();
  await expect(page.getByText(/У ваших проектов этот день ещё не начался/)).toHaveCount(0);
  // One refused request, no shifted repeat.
  expect(await reportRequests(page, "getPortfolioReport")).toBe(before + 1);
});

test("search and order from the keyboard; the environment is part of the URL", async ({ page }) => {
  await page.clock.setFixedTime(KYIV_MIDNIGHT_PAST);
  await page.goto(`${PORTFOLIO}?compare=previous_period`);
  const search = page.getByLabel("Поиск проекта");
  await search.fill("нет-такого-проекта");
  await expect(page.getByText("Ничего не найдено.", { exact: false })).toBeVisible();
  await search.fill("blog.example");
  await expect(page.getByRole("rowheader").filter({ hasText: "Блог Metrilark" })).toHaveCount(1);
  await expect(page.getByRole("status").filter({ hasText: "Показано проектов" })).toHaveText("Показано проектов: 1");
  await search.fill("");
  await search.focus();
  await page.keyboard.press("Tab");
  const order = page.getByLabel("Порядок");
  await expect(order).toBeFocused();
  await order.selectOption("pageviews");
  await expect(page.getByRole("columnheader", { name: "Просмотры" })).toHaveAttribute("aria-sort", "descending");
  await expect(page.getByRole("rowheader").first()).toContainText("Интернет-магазин");
  await order.selectOption("change");
  await expect(page.getByRole("columnheader", { name: "Изменение просмотров" })).toHaveAttribute("aria-sort", "descending");
  await expect(page.getByRole("rowheader").first()).toContainText("Документация");
  await page.getByLabel("Среда").selectOption("staging");
  await expect(page).toHaveURL(/[?&]env=staging(?:&|$)/);
  await expect(rowOf(page, /^Блог Metrilark/)).toBeVisible();
});

test("a project opens with the portfolio's period, and Back returns to the same portfolio", async ({ page }) => {
  await page.clock.setFixedTime(KYIV_MIDNIGHT_PAST);
  await page.goto(`${PORTFOLIO}?from=2026-11-01&to=2026-11-07&compare=previous_period`);
  const link = page.getByRole("link", { name: "Блог Metrilark", exact: true });
  await expect(link).toHaveAttribute("href", `/o/${ORG}/p/prj_01j3tw4000e008000000000051/overview?from=2026-11-01&to=2026-11-07&compare=previous_period`);
  await link.click();
  await expect(page.getByRole("heading", { name: "Обзор проекта", exact: true })).toBeVisible();
  await expect(page).toHaveURL(/\/overview\?from=2026-11-01&to=2026-11-07&compare=previous_period$/);
  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`${PORTFOLIO}\\?from=2026-11-01&to=2026-11-07&compare=previous_period$`));
  await expect(page.getByRole("table")).toContainText("Проекты за 1–7 нояб. 2026");
});

test("nine projects at 1280 px and on a phone: rows one under another, no page overflow, the total last", async ({ page, context, baseURL }) => {
  await context.addCookies([{ name: "mlk_portfolio", value: "nine", url: baseURL ?? "http://localhost:3107" }]);
  await page.clock.setFixedTime(KYIV_MIDNIGHT_PAST);
  for (const [width, height] of [[1280, 800], [390, 844]] as const) {
    await page.setViewportSize({ width, height });
    await page.goto(`${PORTFOLIO}?from=2026-11-01&to=2026-11-07&compare=previous_period`);
    await expect(page.getByRole("status").filter({ hasText: "Показано проектов" })).toHaveText("Показано проектов: 9");
    const rows = page.getByRole("table").getByRole("row").filter({ has: page.getByRole("rowheader") });
    await expect(rows).toHaveCount(10);
    await expect(rows.last()).toContainText("Итого по проектам");
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), `page ${width}`).toBe(true);
    const boxes = await rows.evaluateAll((items) => items.map((item) => { const box = item.getBoundingClientRect(); return { top: box.top, bottom: box.bottom, left: box.left, right: box.right }; }));
    for (const [index, box] of boxes.entries()) {
      expect(box.left, `row ${index} at ${width}`).toBeGreaterThanOrEqual(0);
      expect(box.right, `row ${index} at ${width}`).toBeLessThanOrEqual(width);
      if (index > 0) expect(box.top, `row ${index} at ${width}`).toBeGreaterThanOrEqual(boxes[index - 1]?.bottom ?? 0);
    }
  }
});
