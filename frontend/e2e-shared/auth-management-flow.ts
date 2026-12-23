import { expect, type Page } from "@playwright/test";

import { STEP_UP_ACCEPTED_STATUS } from "./step-up-text";

export type MailSource = (recipient: string, path: string) => Promise<string>;
export type FlowIdentity = { readonly email: string; readonly inviteEmail: string; readonly password: string; readonly suffix: string };

/** Both suites exercise these exact UI steps; only the mailbox adapter differs. */
export async function authManagementFlow(page: Page, mail: MailSource, identity: FlowIdentity): Promise<void> {
  await page.goto("/register");
  await page.getByLabel("Email", { exact: true }).fill(identity.email);
  await page.getByRole("button", { name: "Зарегистрироваться", exact: true }).click();
  await expect(page.getByRole("status").filter({ hasText: "Проверьте почту" })).toBeVisible();
  const verification = await mail(identity.email, "/confirm-email");
  await page.goto(verification);
  await page.getByLabel("Новый пароль", { exact: true }).fill(identity.password);
  await page.getByLabel("Повторите пароль", { exact: true }).fill(identity.password);
  // Loading the fragment page does not consume the token. Only this click does.
  await page.getByRole("button", { name: "Подтвердить email и создать аккаунт" }).click();
  await expect(page).toHaveURL(/\/organizations\/new$/);
  await page.goto("/login");
  await page.getByLabel("Email", { exact: true }).fill(identity.email);
  await page.getByLabel("Пароль", { exact: true }).fill(identity.password);
  await page.getByRole("button", { name: "Войти", exact: true }).click();
  await expect(page).toHaveURL(/\/organizations\/new$/);
  await page.goto("/organizations/new");
  await page.getByLabel("Название организации", { exact: true }).fill(`E2E ${identity.suffix}`);
  await page.getByRole("button", { name: "Создать организацию", exact: true }).click();
  await expect(page).toHaveURL(/\/o\/[^/]+\/manage-projects$/);
  const orgPath = new URL(page.url()).pathname.replace(/\/manage-projects$/, "");
  await page.getByRole("textbox", { name: "Название проекта", exact: true }).fill(`Website ${identity.suffix}`);
  await page.getByLabel("Часовой пояс", { exact: true }).fill("Etc/UTC");
  await page.getByRole("button", { name: "Создать проект", exact: true }).click();
  await expect(page.getByRole("heading", { name: `Website ${identity.suffix}`, exact: true })).toBeVisible();
  await page.getByRole("link", { name: "Настройки проекта", exact: true }).click();
  await page.getByRole("button", { name: "Выпустить ключ", exact: true }).click();
  await page.getByLabel("Название ключа", { exact: true }).fill(`Server ${identity.suffix}`);
  await page.getByRole("button", { name: "Создать ключ", exact: true }).click();
  const stepUp = page.getByRole("dialog", { name: "Подтвердите действие", exact: true });
  await expect(stepUp).toBeVisible();
  await stepUp.getByLabel("Пароль", { exact: true }).fill(identity.password);
  await stepUp.getByRole("button", { name: "Подтвердить", exact: true }).click();
  await expect(stepUp.getByRole("status")).toContainText(STEP_UP_ACCEPTED_STATUS);
  await expect(page.getByTestId("backend-key-secret")).toHaveCount(0);
  await stepUp.getByRole("button", { name: "Повторить", exact: true }).click();
  const secret = page.getByTestId("backend-key-secret");
  await expect(secret).toBeVisible();
  await expect(secret).toContainText("mlk_prod_sk_");
  const value = await secret.textContent();
  expect(value).toBeTruthy();
  await page.reload();
  await expect(page.getByRole("button", { name: "Выпустить ключ", exact: true })).toBeVisible();
  await expect(secret).toHaveCount(0);
  expect(await page.locator("body").textContent()).not.toContain(value);
  await expect(page.getByText(`Server ${identity.suffix}`, { exact: true })).toBeVisible();
  await page.goto(`${orgPath}/team`);
  await page.getByLabel("Email приглашения", { exact: true }).fill(identity.inviteEmail);
  await page.getByRole("button", { name: "Отправить приглашение", exact: true }).click();
  await expect(page.getByText(`Адрес получателя: ${identity.inviteEmail}`, { exact: true })).toBeVisible();
  // Delivery may already be sent in live; queued is explicitly covered in mock.
  const invitation = await mail(identity.inviteEmail, "/invite");
  await page.goto(invitation);
  await page.getByRole("button", { name: "Открыть приглашение", exact: true }).click();
  await expect(page.getByText(identity.inviteEmail, { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Выйти и сменить аккаунт", exact: true }).click();
  await page.getByLabel("Новый пароль", { exact: true }).fill(identity.password);
  await page.getByLabel("Повторите пароль", { exact: true }).fill(identity.password);
  await page.getByRole("button", { name: "Принять приглашение", exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`${orgPath}/projects$`));
  await page.goto(`${orgPath}/team`);
  await expect(page.getByRole("heading", { name: "Команда", exact: true })).toBeVisible();
  await expect(page.getByText(identity.inviteEmail, { exact: true }).first()).toBeVisible();
}
