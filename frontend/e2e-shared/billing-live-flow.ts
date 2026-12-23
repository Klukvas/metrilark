import { expect, type Locator, type Page } from "@playwright/test";
import { z } from "zod";

import type { MailSource } from "./auth-management-flow";
import { STEP_UP_ACCEPTED_STATUS } from "./step-up-text";

/**
 * The steps of the live billing journey (4-05 S9) on the local staging stand
 * with the fake payment provider (4-04 S15): a fresh owner and member who
 * spend no login, the provider's https page with «Оплатить» and «Отклонить»,
 * the return to the dashboard and the answers that arrive by webhook.
 *
 * Login budget (`live-session.ts`): the registration confirmation and the
 * accepted invitation open their sessions without `login`; only the owner's
 * step-up (`reauthenticate`) draws on the stand's 10 per 10 minutes. A
 * step-up keeps the session fresh for 10 minutes, so within the journey only
 * the first protected action asks for the password.
 */

export const BILLING_PASSWORD = "Velvet islands carry amber 42";

export type BillingOrganization = { readonly id: string; readonly name: string; readonly path: string };
export type BillingProject = { readonly id: string; readonly name: string };

const WEBHOOK_TIMEOUT_MS = 60_000;
const checkoutSchema = z.object({ id: z.string().regex(/^chk_[0-9a-z]{26}$/u), url: z.string().url() }).passthrough();

/** The https origin of the fake provider's page on this stand (B1). */
export function providerPageOrigin(): string {
  const origin = process.env.METRILARK_LIVE_FAKE_PROVIDER_PAGE_URL;
  if (!origin?.startsWith("https://")) throw new Error("METRILARK_LIVE_FAKE_PROVIDER_PAGE_URL is not the stand's https page origin");
  return origin;
}

/** Registration through the form; the confirmation opens the session (no login). */
export async function registerOwner(page: Page, mail: MailSource, email: string): Promise<void> {
  await page.goto("/register");
  await page.getByLabel("Email", { exact: true }).fill(email);
  await page.getByRole("button", { name: "Зарегистрироваться", exact: true }).click();
  await expect(page.getByRole("status").filter({ hasText: "Проверьте почту" })).toBeVisible();
  await page.goto(await mail(email, "/confirm-email"));
  await page.getByLabel("Новый пароль", { exact: true }).fill(BILLING_PASSWORD);
  await page.getByLabel("Повторите пароль", { exact: true }).fill(BILLING_PASSWORD);
  await page.getByRole("button", { name: "Подтвердить email и создать аккаунт" }).click();
  await expect(page).toHaveURL(/\/organizations\/new$/u);
}

/** The owner's first organization; its first project starts the 30-day trial. */
export async function createTrialOrganization(page: Page, suffix: string): Promise<{ readonly organization: BillingOrganization; readonly project: BillingProject }> {
  const name = `Billing ${suffix}`;
  await page.getByLabel("Название организации", { exact: true }).fill(name);
  await page.getByRole("button", { name: "Создать организацию", exact: true }).click();
  await expect(page).toHaveURL(/\/o\/[^/]+\/manage-projects$/u);
  const path = new URL(page.url()).pathname.replace(/\/manage-projects$/u, "");
  const id = path.split("/")[2];
  if (!id) throw new Error("Created organization URL has no id");
  const projectName = `Shop ${suffix}`;
  await page.getByRole("textbox", { name: "Название проекта", exact: true }).fill(projectName);
  await page.getByLabel("Часовой пояс", { exact: true }).fill("Etc/UTC");
  await page.getByRole("button", { name: "Создать проект", exact: true }).click();
  const row = projectRow(page, projectName);
  const href = await row.getByRole("link", { name: "Настройки проекта", exact: true }).getAttribute("href");
  const projectId = href?.match(/\/p\/([^/]+)\/settings$/u)?.[1];
  if (!projectId) throw new Error("Created project link has no id");
  return { organization: { id, name, path }, project: { id: projectId, name: projectName } };
}

export function projectRow(page: Page, name: string): Locator {
  return page.getByRole("listitem").filter({ has: page.getByRole("heading", { name, exact: true }) });
}

/** The owner invites `email`; `member` (a context without a session) accepts with a new password. */
export async function inviteMember(owner: Page, member: Page, mail: MailSource, organization: BillingOrganization, email: string): Promise<void> {
  await owner.goto(`${organization.path}/team`);
  await owner.getByLabel("Email приглашения", { exact: true }).fill(email);
  await owner.getByRole("button", { name: "Отправить приглашение", exact: true }).click();
  await expect(owner.getByText(`Адрес получателя: ${email}`, { exact: true })).toBeVisible();
  await member.goto(await mail(email, "/invite"));
  await member.getByRole("button", { name: "Открыть приглашение", exact: true }).click();
  await member.getByLabel("Новый пароль", { exact: true }).fill(BILLING_PASSWORD);
  await member.getByLabel("Повторите пароль", { exact: true }).fill(BILLING_PASSWORD);
  await member.getByRole("button", { name: "Принять приглашение", exact: true }).click();
  await expect(member).toHaveURL(new RegExp(`${organization.path}/projects$`, "u"));
}

function stepUpDialog(page: Page): Locator {
  return page.getByRole("dialog", { name: "Подтвердите действие", exact: true });
}

/** The 403 `reauth_required` dialog: the password, then the same action again. */
export async function answerStepUp(page: Page): Promise<void> {
  const stepUp = stepUpDialog(page);
  await expect(stepUp).toBeVisible();
  await stepUp.getByLabel("Пароль", { exact: true }).fill(BILLING_PASSWORD);
  await stepUp.getByRole("button", { name: "Подтвердить", exact: true }).click();
  await expect(stepUp.getByRole("status")).toContainText(STEP_UP_ACCEPTED_STATUS);
  await stepUp.getByRole("button", { name: "Повторить", exact: true }).click();
  await expect(stepUp).toHaveCount(0);
}

/**
 * A protected action after the journey's first step-up: the session stays
 * fresh for 10 minutes, so the dialog comes back only on a slow run.
 */
export async function answerStepUpIfAsked(page: Page, done: Locator): Promise<void> {
  await expect(stepUpDialog(page).or(done).first()).toBeVisible();
  if (await stepUpDialog(page).isVisible()) await answerStepUp(page);
  await expect(done).toBeVisible();
}

/** Runs `start` (a click that sends `createCheckout`) and waits for the provider's page. */
export async function leaveForProvider(page: Page, organization: BillingOrganization, start: () => Promise<void>): Promise<string> {
  const created = page.waitForResponse((response) => response.request().method() === "POST"
    && new URL(response.url()).pathname === `/api/v1/orgs/${organization.id}/subscription/checkout`);
  await start();
  const response = await created;
  expect(response.status(), "createCheckout").toBe(201);
  const checkout = checkoutSchema.parse(await response.json());
  const origin = providerPageOrigin();
  expect(checkout.url.startsWith(`${origin}/checkout/`), "Checkout.url is on the provider's https page").toBe(true);
  await expect(page).toHaveURL(checkout.url);
  await expect(page.getByRole("heading", { name: "Тестовая оплата", exact: true })).toBeVisible();
  return checkout.id;
}

/** «Оплатить» or «Отклонить» on the fake provider's page; its webhook reaches the API. */
export async function answerOnProvider(page: Page, answer: "Оплатить" | "Отклонить"): Promise<void> {
  const posted = page.waitForResponse((response) => response.request().method() === "POST" && /\/checkout\/[^/]+\/(pay|decline)$/u.test(new URL(response.url()).pathname));
  await page.getByRole("button", { name: answer, exact: true }).click();
  expect((await posted).status(), `the provider's «${answer}»`).toBe(200);
}

/** The provider's page has no way back (B4): the owner returns like the browser's «Назад» would (R4). */
export async function returnFromProvider(page: Page, organization: BillingOrganization, checkoutId: string): Promise<void> {
  await page.goto(`${organization.path}/billing/plan?checkout=${checkoutId}`);
}

export function subscriptionRegion(page: Page): Locator {
  return page.getByRole("region", { name: "Подписка" });
}

/**
 * The subscription answers the provider's webhook, which the screen does not
 * poll for (only a pending checkout is polled): reload until it shows.
 */
export async function reloadUntilVisible(page: Page, target: Locator): Promise<void> {
  await expect(async () => {
    await page.reload();
    await expect(target).toBeVisible({ timeout: 3_000 });
  }).toPass({ timeout: WEBHOOK_TIMEOUT_MS, intervals: [1_000, 2_000] });
}

/** A plan change dialog (upgrade, cancel, resume) after its confirmation was accepted (202). */
export async function closeAcceptedChange(dialog: Locator): Promise<void> {
  await expect(dialog.getByRole("status").filter({ hasText: "Ждём подтверждения провайдера: изменение вступит в силу после него." })).toBeVisible();
  await dialog.getByRole("button", { name: "Закрыть", exact: true }).click();
  await expect(dialog).toHaveCount(0);
}
