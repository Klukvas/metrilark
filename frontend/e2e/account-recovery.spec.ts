import { expect, test } from "@playwright/test";
import { mockMail } from "../e2e-shared/mock-mail";

const PASSWORD = "Velvet islands carry amber 42";

test("recovery requests mail and confirms a new password", async ({ page }) => {
  await page.goto("/recovery");
  await page.getByLabel("Email", { exact: true }).fill("owner@example.com");
  await page.getByRole("button", { name: "Восстановить доступ", exact: true }).click();
  await expect(page.getByRole("status").filter({ hasText: "Проверьте почту" })).toBeVisible();
  await page.goto(await mockMail(page)("owner@example.com", "/recover"));
  await page.getByLabel("Новый пароль", { exact: true }).fill(PASSWORD);
  await page.getByLabel("Повторите пароль", { exact: true }).fill(PASSWORD);
  await page.getByRole("button", { name: "Сохранить новый пароль", exact: true }).click();
  await expect(page).toHaveURL(/\/o\/[^/]+\/projects$/);
});

test("profile, password and email confirmation update account data", async ({ page }) => {
  await page.goto("/account");
  await page.getByLabel("Имя", { exact: true }).fill("Новое имя");
  await page.getByRole("button", { name: "Сохранить имя", exact: true }).click();
  await expect(page.getByRole("status").filter({ hasText: "Имя сохранено" })).toBeVisible();
  await page.reload();
  await expect(page.getByLabel("Имя", { exact: true })).toHaveValue("Новое имя");
  await page.getByLabel("Новый пароль", { exact: true }).fill(PASSWORD);
  await page.getByLabel("Повторите пароль", { exact: true }).fill(PASSWORD);
  await page.getByRole("button", { name: "Сменить пароль", exact: true }).click();
  await expect(page.getByRole("status").filter({ hasText: "Пароль изменён" })).toBeVisible();
  await page.getByLabel("Новый email", { exact: true }).fill("changed@example.com");
  await page.getByRole("button", { name: "Отправить письмо подтверждения", exact: true }).click();
  await expect(page.getByRole("status").filter({ hasText: "Письмо отправлено на changed@example.com" })).toBeVisible();
  await page.goto(await mockMail(page)("changed@example.com", "/confirm-email-change"));
  await page.getByRole("button", { name: "Подтвердить новый email", exact: true }).click();
  await expect(page.getByRole("status")).toContainText("Email изменён");
  await page.goto("/account");
  await expect(page.getByText("Email: changed@example.com", { exact: true })).toBeVisible();
});

test("sessions can be revoked and account deletion lists sole-owner organizations", async ({ page }) => {
  await page.goto("/account");
  await expect(page.getByText("Firefox · macOS", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Выйти везде", exact: true }).click();
  await expect(page.getByRole("status").filter({ hasText: "Остальные сессии завершены" })).toBeVisible();
  await expect(page.getByText("Firefox · macOS", { exact: true })).toHaveCount(0);
  await expect(page.getByText("Chromium · Linux · Это устройство", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Удалить аккаунт", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Удалить аккаунт?" });
  await expect(dialog).toContainText("Данные организаций не удаляются");
  await dialog.getByRole("button", { name: "Удалить аккаунт навсегда", exact: true }).click();
  await expect(dialog.getByRole("alert")).toContainText("владельца");
  await expect(dialog.getByRole("link", { name: "Metrilark Demo", exact: true })).toBeVisible();
  await dialog.getByRole("button", { name: "Сохранить аккаунт", exact: true }).click();
  await expect(dialog).toHaveCount(0);
});
