import { expect, test } from "@playwright/test";

import { STEP_UP_ACCEPTED_STATUS } from "../e2e-shared/step-up-text";

const ORG = "org_01j3tw4000e00800000000005h";

test("read token: create with step-up, one-time reveal, revoke", async ({ page }) => {
  await page.goto(`/o/${ORG}/projects`);
  await page.getByRole("link", { name: "Ключи чтения", exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`/o/${ORG}/read-tokens$`));
  await page.getByRole("button", { name: "Создать ключ", exact: true }).click();
  await expect(page.getByLabel("Название ключа", { exact: true })).toBeFocused();
  await page.getByLabel("Название ключа", { exact: true }).fill("Отчётный бот");
  await page.keyboard.press("Enter");

  const stepUp = page.getByRole("dialog", { name: "Подтвердите действие", exact: true });
  await stepUp.getByLabel("Пароль", { exact: true }).fill("Velvet islands carry amber 42");
  await stepUp.getByRole("button", { name: "Подтвердить", exact: true }).click();
  await expect(stepUp.getByRole("status")).toContainText(STEP_UP_ACCEPTED_STATUS);
  await stepUp.getByRole("button", { name: "Повторить", exact: true }).click();

  const secret = page.getByTestId("read-token-secret");
  await expect(secret).toContainText("mlk_rt_");
  await expect(page.getByRole("button", { name: "Скопировать ключ", exact: true })).toBeFocused();
  const value = (await secret.textContent()) ?? "";
  await expect(page.getByRole("region", { name: "Переменные окружения для MCP-сервера" })).toContainText(`METRILARK_READ_TOKEN=${value}`);
  await page.getByRole("button", { name: "Я сохранил ключ", exact: true }).click();
  await expect(page.getByRole("button", { name: "Создать ключ", exact: true })).toBeFocused();

  await page.reload();
  await expect(page.getByRole("heading", { name: "Отчётный бот", exact: true })).toBeVisible();
  await expect(secret).toHaveCount(0);
  expect(await page.content()).not.toContain(value);
  expect(await page.evaluate(() => JSON.stringify({ ...localStorage, ...sessionStorage }))).not.toContain(value);

  await page.getByRole("button", { name: "Отозвать ключ «Отчётный бот»", exact: true }).click();
  await page.getByRole("button", { name: "Подтвердить отзыв ключа", exact: true }).click();
  await expect(page.getByRole("cell", { name: "Отозван", exact: true })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Отчётный бот", exact: true })).toBeFocused();
});
