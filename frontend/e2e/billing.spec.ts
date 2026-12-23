import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";

import { STEP_UP_ACCEPTED_STATUS } from "../e2e-shared/step-up-text";
import { selectTheme } from "./helpers/theme";
import { startPageClock } from "./helpers/page-clock";

/**
 * «Потребление и подписка» and «Тариф и оплата» on the mock build (4-05 S8).
 * The provider's checkout page is answered here (`page.route`): the gate has
 * no network, and what matters is where the dashboard sends the owner.
 */

const ORG = "org_01j3tw4000e00800000000005h";
const BASE_URL = "http://localhost:3107";
const PROVIDER = "https://fake-provider.metrilark.localhost";
const LIVE_CHECKOUT = "chk_01jfdc0000e00800000000c0a1";
const PASSWORD = "Velvet islands carry amber 42";
const WCAG_AA = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];
const planUrl = (query = "") => `/o/${ORG}/billing/plan${query}`;
const CHANGE = `POST /v1/orgs/${ORG}/subscription/change`;

async function setCookies(page: Page, cookies: Readonly<Record<string, string>>): Promise<void> {
  await page.context().addCookies(Object.entries(cookies).map(([name, value]) => ({ name, value, url: BASE_URL })));
}

async function attempts(page: Page, key: string): Promise<number> {
  return page.evaluate((key) => {
    const state = JSON.parse(sessionStorage.getItem("mlk_mock_state") ?? "{}") as { attempts?: Record<string, number> };
    return state.attempts?.[key] ?? 0;
  }, key);
}

async function routeProvider(page: Page): Promise<void> {
  await page.route(`${PROVIDER}/**`, (route) => route.fulfill({ status: 200, contentType: "text/html", body: "<!doctype html><title>Оплата</title><p>Страница провайдера</p>" }));
}

/** Answers the step-up dialog and repeats the same action. */
async function confirmPassword(page: Page): Promise<void> {
  const stepUp = page.getByRole("dialog", { name: "Подтвердите действие" });
  await expect(stepUp).toBeVisible();
  await stepUp.getByLabel("Пароль", { exact: true }).fill(PASSWORD);
  await stepUp.getByRole("button", { name: "Подтвердить", exact: true }).click();
  await expect(stepUp.getByRole("status")).toContainText(STEP_UP_ACCEPTED_STATUS);
  await stepUp.getByRole("button", { name: "Повторить", exact: true }).click();
  await expect(stepUp).toHaveCount(0);
}

/** The organization's deletion has to be requested before anything can be cancelled (4-05 S7). */
async function requestOrganizationDeletion(page: Page): Promise<void> {
  await page.goto(`/o/${ORG}/settings`);
  await page.getByRole("button", { name: "Удалить организацию", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Удалить организацию?" });
  await dialog.getByRole("textbox", { name: /введите название организации/u }).fill("Metrilark Demo");
  await dialog.getByRole("button", { name: "Подтвердить удаление организации", exact: true }).click();
  await confirmPassword(page);
  await expect(page.getByRole("heading", { name: "Организация удаляется", exact: true })).toBeVisible();
}

async function expectNoAxeViolations(page: Page): Promise<void> {
  const violations = (await new AxeBuilder({ page }).withTags(WCAG_AA).analyze()).violations
    .map((violation) => `${violation.id} (${violation.impact ?? "?"}): ${violation.nodes.map((node) => node.target.join(" ")).join(", ")}`);
  expect(violations).toEqual([]);
}

test("the sidebar leads to the usage, and the owner on to «Тариф и оплата»", async ({ page }) => {
  await page.goto(`/o/${ORG}/projects`);
  await page.getByRole("link", { name: "Потребление и подписка", exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`/o/${ORG}/billing$`));
  await expect(page.getByRole("heading", { level: 1, name: "Потребление и подписка" })).toBeVisible();
  await page.getByRole("link", { name: "Тариф и оплата", exact: true }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Тариф и оплата" })).toBeVisible();
  await expect(page.getByRole("navigation", { name: "Разделы" }).getByRole("link", { name: "Потребление и подписка", exact: true })).toHaveAttribute("aria-current", "true");
});

test("a cancel of the organization's deletion that fails shows cancel_pending_at after the re-read", async ({ page }) => {
  await setCookies(page, { mlk_deletion_case: "cancel-unavailable" });
  await requestOrganizationDeletion(page);
  await expect(page.getByRole("main").getByRole("status").filter({ hasText: "Организация удаляется." })).toBeVisible();
  await page.getByRole("button", { name: "Отменить удаление", exact: true }).click();
  await expect(page.getByRole("alert").filter({ hasText: /^Отмена не завершена \(.+\sUTC\): удаление отложено\. Повторите отмену\.$/u })).toBeVisible();
  await page.reload();
  await expect(page.getByRole("alert").filter({ hasText: /^Отмена не завершена/u })).toBeVisible();
  await expect(page.getByText(/Предыдущая отмена не завершена — повторите её\./u)).toBeVisible();
});

test("changePlan while billing is restoring: the reason, and no request until Retry-After is over", async ({ page }) => {
  await startPageClock(page);
  await setCookies(page, { mlk_billing_seed: "sub-active", mlk_billing_case: "change-billing-restoring" });
  await page.goto(planUrl());
  await page.getByRole("button", { name: "Повысить до этого тарифа: 5 млн событий в месяц" }).click();
  const dialog = page.getByRole("dialog", { name: "Повысить до этого тарифа: 5 млн событий в месяц" });
  const confirm = dialog.getByRole("button", { name: "Повысить тариф", exact: true });
  await confirm.click();
  await expect(dialog.getByText("Оплата временно недоступна: идёт восстановление. Повторите позже.")).toBeVisible();
  await expect(confirm).toBeDisabled();
  expect(await attempts(page, CHANGE)).toBe(1);
  // A restore asks for its whole Retry-After (120 s), not the minute of an outage.
  await page.clock.runFor(110_000);
  await expect(confirm).toBeDisabled();
  await expect(dialog.getByText(/^Осталось \d+ с\.$/u)).toBeVisible();
  expect(await attempts(page, CHANGE)).toBe(1);
  await page.clock.runFor(12_000);
  await expect(confirm).toBeEnabled();
  expect(await attempts(page, CHANGE)).toBe(1);
});

test("a live payment of another plan: «Продолжить оплату» opens it, «Оплатить выбранный» expires it", async ({ page }) => {
  await routeProvider(page);
  // The live checkout stays `pending` while the owner chooses.
  await setCookies(page, { mlk_billing_seed: "sub-pending-live-checkout", mlk_billing_case: "checkout-pending" });
  await page.goto(planUrl(`?checkout=${LIVE_CHECKOUT}`));
  await expect(page.getByRole("status").filter({ hasText: "Ждём подтверждения оплаты." })).toBeVisible();
  const card = page.getByRole("listitem", { name: "5 млн событий в месяц" });
  await expect(card.getByText("Оплата другого тарифа не завершена: 1 млн событий в месяц.")).toBeVisible();
  await card.getByRole("button", { name: "Продолжить оплату", exact: true }).click();
  await expect(page).toHaveURL(`${PROVIDER}/checkout/fcs_01jfdc0000e00800000000c0a1`);
  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`\\?checkout=${LIVE_CHECKOUT}$`));
  await page.getByRole("listitem", { name: "5 млн событий в месяц" }).getByRole("button", { name: "Оплатить выбранный: 5 млн событий в месяц" }).click();
  await expect(page).toHaveURL(new RegExp(`^${PROVIDER}/checkout/fcs_\\d+$`));
  await page.context().clearCookies({ name: "mlk_billing_case" });
  await page.goto(planUrl(`?checkout=${LIVE_CHECKOUT}`));
  await expect(page.getByRole("alert").filter({ hasText: "Сессия оплаты истекла." })).toBeVisible();
});

test("a pending payment without the return is not called accepted: «Продолжить оплату» opens the live checkout (QA 4-05 M1)", async ({ page }) => {
  await routeProvider(page);
  await setCookies(page, { mlk_billing_seed: "sub-pending-live-checkout", mlk_billing_case: "checkout-pending" });
  await page.goto(planUrl());
  const subscription = page.getByRole("region", { name: "Подписка" });
  await expect(subscription.getByText("Оплата тарифа «1 млн событий в месяц» не завершена.")).toBeVisible();
  await expect(subscription.getByText(/Оплата принята/u)).toHaveCount(0);
  await expect(page.getByRole("listitem", { name: "5 млн событий в месяц" }).getByText("Недоступно, пока не завершена оплата тарифа «1 млн событий в месяц»")).toBeVisible();
  await subscription.getByRole("button", { name: "Продолжить оплату", exact: true }).click();
  await expect(page).toHaveURL(`${PROVIDER}/checkout/fcs_01jfdc0000e00800000000c0a1`);
});

test("«Оставить текущий тариф» asks no password and removes the scheduled downgrade", async ({ page }) => {
  await setCookies(page, { mlk_billing_seed: "sub-active-scheduled-downgrade" });
  await page.goto(planUrl());
  const subscription = page.getByRole("region", { name: "Подписка" });
  await expect(subscription.getByText(/тариф «1 млн событий в месяц»\.$/u)).toBeVisible();
  await subscription.getByRole("button", { name: "Оставить текущий тариф", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Оставить текущий тариф?" });
  await dialog.getByRole("button", { name: "Оставить текущий тариф", exact: true }).click();
  await expect(dialog.getByText("Ждём подтверждения провайдера: изменение вступит в силу после него.")).toBeVisible();
  await expect(page.getByRole("dialog", { name: "Подтвердите действие" })).toHaveCount(0);
  expect(await attempts(page, CHANGE)).toBe(1);
  await page.reload();
  await expect(page.getByRole("region", { name: "Подписка" }).getByText("Тариф «5 млн событий в месяц».")).toBeVisible();
  await expect(page.getByRole("region", { name: "Подписка" }).getByText(/тариф «1 млн событий в месяц»\.$/u)).toHaveCount(0);
});

test("the return with ?checkout= waits while pending and shows the confirmed payment", async ({ page }) => {
  await setCookies(page, { mlk_billing_seed: "sub-pending-live-checkout" });
  await page.goto(planUrl(`?checkout=${LIVE_CHECKOUT}`));
  await expect(page.getByRole("status").filter({ hasText: "Ждём подтверждения оплаты." })).toBeVisible();
  await expect(page.getByRole("status").filter({ hasText: "Оплата подтверждена." })).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole("region", { name: "Подписка" }).getByText("Тариф «1 млн событий в месяц».")).toBeVisible();
});

test("a decline that arrives while polling: the failure, and the subscription is read again out of pending (QA 4-05 M2)", async ({ page }) => {
  await setCookies(page, { mlk_billing_seed: "sub-pending-live-checkout", mlk_checkout_outcome: "payment_failed" });
  await page.goto(planUrl(`?checkout=${LIVE_CHECKOUT}`));
  const subscription = page.getByRole("region", { name: "Подписка" });
  await expect(page.getByRole("status").filter({ hasText: "Ждём подтверждения оплаты." })).toBeVisible();
  await expect(subscription.getByText("Оплата тарифа «1 млн событий в месяц» не завершена.")).toBeVisible();
  await expect(page.getByRole("alert").filter({ hasText: "Оплата отклонена. Проверьте способ оплаты и попробуйте снова." })).toBeVisible({ timeout: 15_000 });
  await expect(subscription.getByText(/^Пробный период до /u)).toBeVisible();
  await expect(subscription.getByText(/не завершена/u)).toHaveCount(0);
  await expect(page.getByRole("listitem", { name: "5 млн событий в месяц" }).getByRole("button", { name: "Выбрать тариф 5 млн событий в месяц" })).toBeVisible();
});

test("an upgrade asks for the password and repeats the same change", async ({ page }) => {
  await setCookies(page, { mlk_billing_seed: "sub-active" });
  await page.goto(planUrl());
  await page.getByRole("button", { name: "Повысить до этого тарифа: 5 млн событий в месяц" }).click();
  const dialog = page.getByRole("dialog", { name: "Повысить до этого тарифа: 5 млн событий в месяц" });
  await dialog.getByRole("button", { name: "Повысить тариф", exact: true }).click();
  await confirmPassword(page);
  await expect(dialog.getByText("Ждём подтверждения провайдера: изменение вступит в силу после него.")).toBeVisible();
  expect(await attempts(page, CHANGE)).toBe(2);
});

test("axe AA at 320 px: the usage screen, whose by-project table scrolls (QA 4-05 m4)", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 720 });
  await page.goto(`/o/${ORG}/billing`);
  await expect(page.getByRole("region", { name: "Квота" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Таблица: По проектам" })).toBeVisible();
  await expectNoAxeViolations(page);
});

for (const theme of ["light", "dark"] as const) {
  test(`axe AA: the usage, the subscription and the organization's deletion, ${theme}`, async ({ page }) => {
    await page.goto(`/o/${ORG}/billing`);
    await selectTheme(page, theme);
    await expect(page.getByRole("region", { name: "Квота" })).toBeVisible();
    await expect(page.getByRole("region", { name: "Оплата" })).toBeVisible();
    await expectNoAxeViolations(page);
    await page.goto(planUrl());
    await expect(page.getByRole("listitem", { name: "5 млн событий в месяц" })).toBeVisible();
    await expectNoAxeViolations(page);
    await requestOrganizationDeletion(page);
    await expect(page.getByRole("button", { name: "Отменить удаление", exact: true })).toBeVisible();
    await expectNoAxeViolations(page);
  });
}
