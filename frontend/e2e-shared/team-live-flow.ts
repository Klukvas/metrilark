import { expect, type APIRequestContext, type Page } from "@playwright/test";
import { z } from "zod";

import type { MailSource } from "./auth-management-flow";
import { unsafeHeaders } from "./project-live";
import type { DemoStand } from "./report-live-flow";
import { STEP_UP_ACCEPTED_STATUS } from "./step-up-text";

/**
 * Members a live journey adds to the demo organization and removes again
 * (4-13 S8, S9). The invited member's session comes from the accepted
 * invitation, without a login. An admin invitation asks the owner for a
 * step-up (createInvitation, x-step-up: granting-admin-or-owner) unless the
 * owner's last one is under 10 minutes old (ADR-0003 п. 11): that answer is
 * one login of the run's budget (`live-session.ts`).
 */

export const MEMBER_PASSWORD = "Quiet harbours keep cedar 73";

const ROLE_OPTIONS = { admin: "Администратор", viewer: "Наблюдатель" } as const;

const membersSchema = z.object({ items: z.array(z.object({ user_id: z.string(), email: z.string().nullable() }).passthrough()) }).passthrough();
const invitationsSchema = z.object({ items: z.array(z.object({ id: z.string(), email: z.string().nullable(), state: z.string() }).passthrough()) }).passthrough();

const orgApi = (stand: DemoStand): string => `/api/v1/orgs/${stand.organization}`;

function stepUpDialog(page: Page) {
  return page.getByRole("dialog", { name: "Подтвердите действие", exact: true });
}

/** The 403 `reauth_required` dialog: the password, then the same action again. One login of the budget. */
export async function answerStepUp(page: Page, password: string): Promise<void> {
  const stepUp = stepUpDialog(page);
  await expect(stepUp).toBeVisible();
  await stepUp.getByLabel("Пароль", { exact: true }).fill(password);
  await stepUp.getByRole("button", { name: "Подтвердить", exact: true }).click();
  await expect(stepUp.getByRole("status")).toContainText(STEP_UP_ACCEPTED_STATUS);
  await stepUp.getByRole("button", { name: "Повторить", exact: true }).click();
  await expect(stepUp).toHaveCount(0);
}

/** «Команда»: an invitation of `role`; returns whether the owner had to answer a step-up. */
export async function inviteToDemo(page: Page, stand: DemoStand, email: string, role: keyof typeof ROLE_OPTIONS): Promise<boolean> {
  await page.goto(`/o/${stand.organization}/team`);
  await page.getByLabel("Email приглашения", { exact: true }).fill(email);
  // The select by role: its label's text also holds the options' texts.
  await page.getByRole("combobox", { name: "Роль приглашения", exact: true }).selectOption({ label: ROLE_OPTIONS[role] });
  await page.getByRole("button", { name: "Отправить приглашение", exact: true }).click();
  const sent = page.getByText(`Адрес получателя: ${email}`, { exact: true });
  await expect(stepUpDialog(page).or(sent).first()).toBeVisible();
  const isStepUpAsked = await stepUpDialog(page).isVisible();
  if (isStepUpAsked) await answerStepUp(page, stand.password);
  await expect(sent).toBeVisible();
  return isStepUpAsked;
}

/** The invitation's letter opened in a context without a session: accepting it opens the member's session. */
export async function acceptInvitation(member: Page, mail: MailSource, stand: DemoStand, email: string): Promise<void> {
  await member.goto(await mail(email, "/invite"));
  await member.getByRole("button", { name: "Открыть приглашение", exact: true }).click();
  await member.getByLabel("Новый пароль", { exact: true }).fill(MEMBER_PASSWORD);
  await member.getByLabel("Повторите пароль", { exact: true }).fill(MEMBER_PASSWORD);
  await member.getByRole("button", { name: "Принять приглашение", exact: true }).click();
  await expect(member).toHaveURL(new RegExp(`/o/${stand.organization}/projects$`, "u"));
}

/** The demo organization as it was: the member's membership, or the invitation if it was never accepted. No step-up. */
export async function removeFromDemo(request: APIRequestContext, stand: DemoStand, email: string): Promise<void> {
  const members = await request.get(`${orgApi(stand)}/members`);
  expect(members.status(), "listMembers").toBe(200);
  for (const member of membersSchema.parse(await members.json()).items.filter((item) => item.email === email)) {
    const removed = await request.delete(`${orgApi(stand)}/members/${member.user_id}`, { headers: await unsafeHeaders(request) });
    expect([204, 404], `removeMember: ${await removed.text()}`).toContain(removed.status());
  }
  const invitations = await request.get(`${orgApi(stand)}/invitations`);
  expect(invitations.status(), "listInvitations").toBe(200);
  for (const invitation of invitationsSchema.parse(await invitations.json()).items.filter((item) => item.email === email && item.state === "pending")) {
    const revoked = await request.delete(`${orgApi(stand)}/invitations/${invitation.id}`, { headers: await unsafeHeaders(request) });
    expect([204, 404, 409], `revokeInvitation: ${await revoked.text()}`).toContain(revoked.status());
  }
}
