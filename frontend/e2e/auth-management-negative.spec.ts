import { expect, test, type Page } from "@playwright/test";
import { mockMail } from "../e2e-shared/mock-mail";
import { STEP_UP_ACCEPTED_STATUS } from "../e2e-shared/step-up-text";

const ORG = "org_01j3tw4000e00800000000005h";
async function setScenario(page: Page, value: string): Promise<void> {
  await page.context().addCookies([{ name: "mlk_auth_scenario", value, url: "http://localhost:3107" }]);
}
async function attempts(page: Page, key: string): Promise<number> {
  return page.evaluate((key) => {
    const state = JSON.parse(sessionStorage.getItem("mlk_mock_state") ?? "{}") as { attempts?: Record<string, number> };
    return state.attempts?.[key] ?? 0;
  }, key);
}

test("insufficient_role is an error and keeps organization content visible", async ({ page }) => {
  await setScenario(page, "insufficient_role");
  await page.goto(`/o/${ORG}/team`);
  await page.getByLabel("Email приглашения").fill("denied@example.com");
  await page.getByRole("button", { name: "Отправить приглашение", exact: true }).click();
  await expect(page.getByRole("main").getByRole("alert")).toContainText(/прав|доступ/);
  await expect(page.getByRole("heading", { name: "Команда", exact: true })).toBeVisible();
  await expect(page.getByText("owner@example.com", { exact: true }).first()).toBeVisible();
});

test("503 honors Retry-After and requires an explicit retry", async ({ page }) => {
  await setScenario(page, "unavailable_once");
  await page.goto("/register");
  await page.getByLabel("Email", { exact: true }).fill("retry@example.com");
  const submit = page.getByRole("button", { name: "Зарегистрироваться", exact: true });
  await submit.click();
  await expect(page.getByRole("dialog").getByRole("alert")).toContainText(/временно недоступен/);
  await expect(submit).toBeDisabled();
  expect(await attempts(page, "POST /auth/register")).toBe(1);
  await expect(submit).toBeEnabled();
  expect(await attempts(page, "POST /auth/register")).toBe(1);
  await submit.click();
  await expect(page.getByRole("status").filter({ hasText: "Проверьте почту" })).toBeVisible();
  expect(await attempts(page, "POST /auth/register")).toBe(2);
});

test("two rapid submits issue one mutation", async ({ page }) => {
  await setScenario(page, "slow");
  await page.goto("/register");
  await page.getByLabel("Email", { exact: true }).fill("double@example.com");
  await page.getByRole("button", { name: "Зарегистрироваться", exact: true }).evaluate((button) => { const form = button.closest("form"); form?.requestSubmit(); form?.requestSubmit(); });
  await expect(page.getByRole("status").filter({ hasText: "Проверьте почту" })).toBeVisible();
  expect(await attempts(page, "POST /auth/register")).toBe(1);
});

test("fragment token is removed from address and consumed only after confirmation", async ({ page }) => {
  await page.goto("/register");
  await page.getByLabel("Email", { exact: true }).fill("token@example.com");
  await page.getByRole("button", { name: "Зарегистрироваться", exact: true }).click();
  await expect(page.getByRole("status").filter({ hasText: "Проверьте почту" })).toBeVisible();
  const link = await mockMail(page)("token@example.com", "/confirm-email");
  await page.goto(link);
  await expect(page.getByLabel("Новый пароль", { exact: true })).toBeVisible();
  await expect(page).toHaveURL(/\/confirm-email$/);
  expect(await attempts(page, "POST /auth/register/confirm")).toBe(0);
  await page.getByLabel("Новый пароль", { exact: true }).fill("Velvet islands carry amber 42");
  await page.getByLabel("Повторите пароль", { exact: true }).fill("Velvet islands carry amber 42");
  await page.getByRole("button", { name: "Подтвердить email и создать аккаунт" }).click();
  await expect(page).toHaveURL(/\/organizations\/new$/);
  await page.goto(link);
  await page.getByLabel("Новый пароль", { exact: true }).fill("Velvet islands carry amber 42");
  await page.getByLabel("Повторите пароль", { exact: true }).fill("Velvet islands carry amber 42");
  await page.getByRole("button", { name: "Подтвердить email и создать аккаунт" }).click();
  await expect(page.getByRole("main").getByRole("alert")).toBeVisible();
  await expect(page).toHaveURL(/\/confirm-email$/);
});

test("step-up confirms password and waits for an explicit repeat", async ({ page }) => {
  await setScenario(page, "reauth_required");
  await page.goto(`/o/${ORG}/settings`);
  await page.getByLabel("Название организации", { exact: true }).fill("Renamed after step-up");
  await page.getByRole("button", { name: "Сохранить название", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Подтвердите действие" });
  await expect(dialog).toBeVisible();
  await dialog.getByLabel("Пароль", { exact: true }).fill("Velvet islands carry amber 42");
  await dialog.getByRole("button", { name: "Подтвердить", exact: true }).click();
  await expect(dialog.getByRole("status")).toContainText(STEP_UP_ACCEPTED_STATUS);
  expect(await attempts(page, `PATCH /v1/orgs/${ORG}`)).toBe(1);
  await dialog.getByRole("button", { name: "Повторить", exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(await attempts(page, `PATCH /v1/orgs/${ORG}`)).toBe(2);
  await page.reload();
  await expect(page.getByLabel("Название организации", { exact: true })).toHaveValue("Renamed after step-up");
});
