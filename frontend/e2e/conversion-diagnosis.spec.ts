import { expect, test, type Page } from "@playwright/test";

import { BASE, expectNoAxeViolations } from "./helpers/report-mock";

/**
 * The plan's conversion diagnosis on the mock build (4-02 S10), end to end:
 * pick a goal on the overview, turn on the comparison, read the goal's KPI
 * with their change, filter by a source from its card, open a funnel from the
 * sidebar with the same filter and see where visitors drop off, take the
 * filter off, and come Back to the same period. axe finds nothing on the
 * overview with the goals card.
 */

const OVERVIEW = `${BASE}/overview`;
const PERIOD = "from=2026-11-01&to=2026-11-07";
const GOAL_ID = "goal_01j3tw4000e008000000000061";
const chips = (page: Page) => page.getByRole("list", { name: "Применённые фильтры" });
const kpi = (page: Page, label: string) => page.getByRole("list", { name: "Показатели" }).getByRole("listitem").filter({ hasText: label });
const goalsCard = (page: Page) => page.getByRole("region", { name: "Цели", exact: true });
const funnelSteps = (page: Page) => page.getByRole("region", { name: "Отчёт воронки" }).getByRole("table", { name: "Шаги воронки" });

async function openOverview(page: Page): Promise<void> {
  await page.goto(`${OVERVIEW}?${PERIOD}`);
  await expect(page.getByRole("heading", { level: 1, name: "Обзор проекта" })).toBeVisible();
  await expect(page.getByRole("status", { name: /^Загрузка/ })).toHaveCount(0);
}

test("goal → comparison → a source as a filter → the funnel with the same filter → off → Back keeps the period", async ({ page }) => {
  await openOverview(page);

  await page.getByRole("combobox", { name: "Цель" }).selectOption({ label: "Регистрация" });
  await expect(page).toHaveURL(new RegExp(`[?&]goal=${GOAL_ID}(?:&|$)`));
  // The URL holds the state: the box is checked once the navigation lands, not on the click itself.
  await page.getByRole("checkbox", { name: "Сравнить с прошлым периодом" }).click();
  await expect(page).toHaveURL(/[?&]compare=previous_period(?:&|$)/);
  await expect(page.getByRole("checkbox", { name: "Сравнить с прошлым периодом" })).toBeChecked();

  // The goal's KPI: the value and its change — percentage points for the conversion, percent for the events.
  await expect(kpi(page, "Конверсия")).toContainText("3,9 %");
  await expect(kpi(page, "Конверсия")).toContainText("п.п.");
  await expect(kpi(page, "Достижения цели")).toContainText("52");
  await expect(kpi(page, "Достижения цели")).toContainText("%");
  await expect(goalsCard(page).getByRole("button", { name: "Выбрать цель Регистрация", exact: true })).toHaveAttribute("aria-pressed", "true");

  await page.getByRole("region", { name: "Источники", exact: true }).getByRole("table").getByRole("button", { name: "GitHub", exact: true }).click();
  await expect(page).toHaveURL(/[?&]filter=referrer_source%3Ais%3AGitHub(?:&|$)/);
  await expect(chips(page)).toContainText("Источник равно GitHub");

  // The sidebar carries the report context to the funnels, and the list to a funnel.
  await page.getByRole("navigation", { name: "Разделы" }).getByRole("link", { name: "Воронки", exact: true }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Воронки" })).toBeVisible();
  await page.getByRole("link", { name: "Покупка за час" }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Покупка за час" })).toBeVisible();
  await expect(page).toHaveURL(new RegExp(`\\?${PERIOD}&.*filter=referrer_source%3Ais%3AGitHub`));
  await expect(chips(page)).toContainText("Источник равно GitHub");
  // Where the visitors drop off: the loss to the previous step, row by row.
  const rows = funnelSteps(page).getByRole("row");
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(2)).toContainText(/400/);
  await expect(rows.nth(3)).toContainText(/240/);
  // A funnel report has no comparison to offer.
  await expect(page.getByRole("checkbox", { name: "Сравнить с прошлым периодом" })).toHaveCount(0);

  await page.getByRole("button", { name: "Удалить фильтр: Источник равно GitHub" }).click();
  await expect(chips(page)).toHaveCount(0);
  await expect(page).not.toHaveURL(/filter=/);

  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`\\?${PERIOD}&`));
  await expect(page.getByRole("heading", { level: 1, name: "Покупка за час" })).toBeVisible();
});

test("axe finds nothing on the overview with the goals card", async ({ page }) => {
  await openOverview(page);
  await expect(goalsCard(page).getByRole("table", { name: "Цели за период" })).toBeVisible();
  await expectNoAxeViolations(page);
});
