import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { expect, type APIRequestContext, type Page } from "@playwright/test";
import { z } from "zod";
import { GATE_ACTION_TIMEOUT } from "./gate-action-diagnostics";
import { gateMailLink, loadGateTokenWithoutClick } from "./gate-token-pages";

const authVectors = z.object({ email_display: z.array(z.object({ id: z.string(), input: z.string(), email: z.string(), email_display: z.string() })) })
  .parse(JSON.parse(readFileSync(new URL("../../docs/contracts/fixtures/vectors/auth.json", import.meta.url), "utf8")));

export type GateIdentity = { readonly email: string; readonly password: string; readonly suffix: string };
export type GateOrganization = { readonly id: string; readonly name: string; readonly path: string };
export type GateProject = { readonly id: string; readonly name: string };

/** Each scenario owns fresh recipients and tenants on the disposable live stack. */
export async function registerGateOwner(page: Page, request: APIRequestContext, origin: string): Promise<GateIdentity> {
  const suffix = randomUUID();
  const identity = { email: `gate-${suffix}@example.com`, password: "Velvet islands carry amber 42", suffix };
  await page.goto("/register");
  await page.getByLabel("Email", { exact: true }).fill(identity.email);
  await page.getByRole("button", { name: "Зарегистрироваться", exact: true }).click();
  await expect(page.getByRole("status").filter({ hasText: "Проверьте почту" })).toBeVisible();
  await loadGateTokenWithoutClick(page, await gateMailLink(request, origin, identity.email, "/confirm-email"), "/confirm-email", "Подтвердить email и создать аккаунт");
  const confirmed = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/auth/register/confirm" && response.request().method() === "POST");
  await page.getByLabel("Новый пароль", { exact: true }).fill(identity.password);
  await page.getByLabel("Повторите пароль", { exact: true }).fill(identity.password);
  await page.getByRole("button", { name: "Подтвердить email и создать аккаунт" }).click();
  expect((await confirmed).status(), "owned registration token still valid after no-click load").toBe(200);
  await expect.poll(() => new URL(page.url()).pathname, { timeout: GATE_ACTION_TIMEOUT }).toBe("/organizations/new");
  return identity;
}

export async function createGateOrganization(page: Page, name: string): Promise<GateOrganization> {
  await page.goto("/organizations/new");
  await page.getByLabel("Название организации", { exact: true }).fill(name);
  await page.getByRole("button", { name: "Создать организацию", exact: true }).click();
  await expect(page).toHaveURL(/\/o\/[^/]+\/manage-projects$/, { timeout: GATE_ACTION_TIMEOUT });
  const path = new URL(page.url()).pathname.replace(/\/manage-projects$/, "");
  const id = path.split("/")[2];
  if (!id) throw new Error("Created organization URL has no id");
  return { id, name, path };
}

export async function createGateProject(page: Page, org: GateOrganization, name: string): Promise<GateProject> {
  await page.goto(`${org.path}/manage-projects`);
  await page.getByRole("textbox", { name: "Название проекта", exact: true }).fill(name);
  await page.getByLabel("Часовой пояс", { exact: true }).fill("Etc/UTC");
  await page.getByRole("button", { name: "Создать проект", exact: true }).click();
  const row = page.getByRole("listitem").filter({ has: page.getByRole("heading", { name, exact: true }) });
  await expect(row).toBeVisible();
  const href = await row.getByRole("link", { name: "Настройки проекта", exact: true }).getAttribute("href");
  const id = href?.match(/\/p\/([^/]+)\/settings$/)?.[1];
  if (!id) throw new Error("Created project link has no id");
  return { id, name };
}

export async function inviteGateViewer(owner: Page, member: Page, request: APIRequestContext, org: GateOrganization, origin: string, vectorId: "bucher" | "mixed-cyrillic-latin"): Promise<string> {
  // Consume the contract's exact UTS-39 vectors; no browser-side Unicode oracle.
  const vector = authVectors.email_display.find((entry) => entry.id === vectorId);
  if (!vector) throw new Error("Missing invitation contract vector");
  const email = vector.email;
  await owner.goto(`${org.path}/team`);
  await owner.getByLabel("Email приглашения", { exact: true }).fill(vector.input);
  await owner.getByRole("button", { name: "Отправить приглашение", exact: true }).click();
  await expect(owner.getByText(`Адрес получателя: ${vector.email_display}`, { exact: true })).toBeVisible();
  if (vector.email_display !== email) await expect(owner.getByText(`адрес отправки: ${email}`, { exact: true })).toBeVisible();
  await loadGateTokenWithoutClick(member, await gateMailLink(request, origin, email, "/invite"), "/invite", "Открыть приглашение");
  const lookup = member.waitForResponse((response) => new URL(response.url()).pathname === "/api/auth/invitations/lookup" && response.request().method() === "POST");
  await member.getByRole("button", { name: "Открыть приглашение", exact: true }).click();
  expect((await lookup).status(), "owned invitation token still valid after no-click load").toBe(200);
  await expect(member.getByText(`Получатель: ${vector.email_display}`, { exact: true })).toBeVisible();
  if (vector.email_display !== email) await expect(member.getByText(`адрес отправки: ${email}`, { exact: true })).toBeVisible();
  await member.getByLabel("Новый пароль", { exact: true }).fill("Velvet islands carry amber 42");
  await member.getByLabel("Повторите пароль", { exact: true }).fill("Velvet islands carry amber 42");
  const accepted = member.waitForResponse((response) => new URL(response.url()).pathname === "/api/auth/invitations/accept" && response.request().method() === "POST");
  await member.getByRole("button", { name: "Принять приглашение", exact: true }).click();
  expect((await accepted).status(), "owned invitation explicitly accepted").toBe(200);
  await expect.poll(() => new URL(member.url()).pathname, { timeout: GATE_ACTION_TIMEOUT }).toBe(`${org.path}/projects`);
  return email;
}

/** Read status/code only; never attach cookie, CSRF token or response secrets. */
export async function gateGet(page: Page, path: string): Promise<{ readonly status: number; readonly code?: string }> {
  const response = await page.request.get(path);
  const body: unknown = await response.json();
  const error = z.object({ code: z.string() }).safeParse(body);
  return { status: response.status(), ...(error.success ? { code: error.data.code } : {}) };
}
