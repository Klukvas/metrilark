import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

import { selectTheme } from "./helpers/theme";

/**
 * The three release blockers of the 5-04 UI audit on the mock build:
 * the first-run empty state of a new organization (B2), the billing banner
 * in the shell (B3) and plan names for customers (B1). Axe in both themes.
 */

const ORG = "org_01j3tw4000e00800000000005h";
const EMPTY_ORG = "org_01j3tw4000e00800000000007a";
const BASE_URL = "http://localhost:3107";
const WCAG_AA = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];

async function setCookies(page: Page, cookies: Readonly<Record<string, string>>): Promise<void> {
  await page.context().addCookies(Object.entries(cookies).map(([name, value]) => ({ name, value, url: BASE_URL })));
}

async function expectNoAxeViolations(page: Page): Promise<void> {
  const violations = (await new AxeBuilder({ page }).withTags(WCAG_AA).analyze()).violations
    .map((violation) => `${violation.id} (${violation.impact ?? "?"}): ${violation.nodes.map((node) => node.target.join(" ")).join(", ")}`);
  expect(violations).toEqual([]);
}

test("B2: a member who may not create a project is told whom to ask, with no button", async ({ page }) => {
  await page.goto(`/o/${EMPTY_ORG}/projects`);
  await expect(page.getByRole("heading", { name: "Проектов пока нет" })).toBeVisible();
  await expect(page.getByText("Создать проект могут владелец и администратор организации.")).toBeVisible();
  await expect(page.getByRole("link", { name: "Создать проект" })).toHaveCount(0);
});

for (const theme of ["light", "dark"] as const) {
  test(`B2: a new organization says what a project is and offers «Создать проект», ${theme}`, async ({ page }) => {
    await setCookies(page, { mlk_role: "owner" });
    await page.goto(`/o/${EMPTY_ORG}/projects`);
    await selectTheme(page, theme);
    await expect(page.getByRole("heading", { name: "Создайте первый проект" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Создать проект" })).toHaveAttribute("href", `/o/${EMPTY_ORG}/manage-projects`);
    await expect(page.getByText("Данные устарели")).toHaveCount(0);
    await expect(page.getByRole("group", { name: "Период" })).toHaveCount(0);
    await expectNoAxeViolations(page);
  });

  test(`B3: a failed payment is said on the projects page, ${theme}`, async ({ page }) => {
    await setCookies(page, { mlk_billing_seed: "sub-past-due" });
    await page.goto(`/o/${ORG}/projects`);
    await selectTheme(page, theme);
    const banner = page.getByRole("status").filter({ hasText: "Платёж не прошёл" });
    await expect(banner).toBeVisible();
    await expect(banner.getByRole("link", { name: "Подробнее об оплате" })).toHaveAttribute("href", `/o/${ORG}/billing/plan`);
    await expectNoAxeViolations(page);
  });

  test(`B3: an ended trial stops intake and the banner says so, ${theme}`, async ({ page }) => {
    await setCookies(page, { mlk_billing_seed: "sub-none-trial-expired-kept" });
    await page.goto(`/o/${ORG}/projects`);
    await selectTheme(page, theme);
    const banner = page.getByRole("alert").filter({ hasText: "Пробный период закончился, приём событий остановлен" });
    await expect(banner).toBeVisible();
    await expect(banner.getByRole("link", { name: "Выбрать тариф" })).toBeVisible();
    await expectNoAxeViolations(page);
  });
}

test("B3: a live checkout does not hide stopped intake", async ({ page }) => {
  await setCookies(page, { mlk_billing_seed: "sub-pending-stored" });
  await page.goto(`/o/${ORG}/projects`);
  const banner = page.getByRole("alert").filter({ hasText: "Приём событий остановлен" });
  await expect(banner).toContainText("Оплата ещё не завершена");
  await expect(banner.getByRole("link", { name: "Продолжить оплату" })).toBeVisible();
});

test("B3: a used-up volume wins over a failed payment: intake is stopped, not «accepted until a date»", async ({ page }) => {
  await setCookies(page, { mlk_billing_seed: "sub-past-due", mlk_quota_stopped: "1" });
  await page.goto(`/o/${ORG}/projects`);
  const banner = page.getByRole("alert").filter({ hasText: "исчерпан объём тарифа" });
  await expect(banner).toContainText("Платёж тоже не прошёл");
  await expect(banner).not.toContainText("До этого события принимаются");
});

test("B3: a used-up volume under a live checkout is not hidden", async ({ page }) => {
  await setCookies(page, { mlk_billing_seed: "sub-pending-live-checkout", mlk_quota_stopped: "1" });
  await page.goto(`/o/${ORG}/projects`);
  const banner = page.getByRole("alert").filter({ hasText: "исчерпан объём тарифа" });
  await expect(banner).toContainText("Оплата ещё не завершена");
  await expect(banner.getByRole("link", { name: "Продолжить оплату" })).toBeVisible();
});

test("B3: the billing page says it once, with no shell banner and no button, and not «Платёж не запланирован»", async ({ page }) => {
  await setCookies(page, { mlk_billing_seed: "sub-past-due" });
  await page.goto(`/o/${ORG}/billing`);
  await expect(page.getByRole("region", { name: "Квота" })).toBeVisible();
  await expect(page.getByText("Платёж не запланирован.")).toHaveCount(0);
  await expect(page.getByRole("region", { name: "Оплата" })).toContainText("Последний платёж не прошёл");
  await expect(page.getByRole("link", { name: "Подробнее об оплате" })).toHaveCount(0);
  await expect(page.getByRole("status").filter({ hasText: "Платёж не прошёл" })).toHaveCount(0);
});

test("B1: the plan list names plans for customers and says once that prices are pending", async ({ page }) => {
  await page.goto(`/o/${ORG}/billing/plan`);
  await expect(page.getByRole("listitem", { name: "1 млн событий в месяц" })).toBeVisible();
  await expect(page.getByText("Цены тарифов уточняются.")).toHaveCount(1);
  await expect(page.getByText(/paid_\d|«trial»|Тариф: trial/u)).toHaveCount(0);
});
