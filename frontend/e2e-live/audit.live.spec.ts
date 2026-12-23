import { randomUUID } from "node:crypto";
import { expect, test, type APIRequestContext, type Page } from "@playwright/test";
import { z } from "zod";

import { expectNoAxeViolations } from "../e2e-shared/goals-live-flow";
import { asDemoOwner, useDemoSession } from "../e2e-shared/live-session";
import { demoStand, type DemoStand } from "../e2e-shared/report-live-flow";
import { acceptInvitation, inviteToDemo, removeFromDemo } from "../e2e-shared/team-live-flow";
import { mailpitMail } from "./mailpit";

/**
 * 4-13 S8 live «Журнал аудита» on the local staging stand. The demo owner
 * invites an admin through «Команда»; an admin invitation asks for the
 * owner's password (createInvitation, x-step-up: granting-admin-or-owner),
 * the run's one login here (`live-session.ts`). The journal then shows
 * `member.invited` under the owner's own name, and the admin, whose session
 * comes from the accepted invitation without a login, gets «Недостаточно
 * прав» and no journal. The admin leaves the demo organization at the end.
 */

/** The journal is written with the invitation; the poll only covers the API's way back. */
const AUDIT_TIMEOUT_MS = 30_000;
const CLOCK_SKEW_MS = 5_000;
const USER_ACTOR = "Пользователь";

const sessionSchema = z.object({ user: z.object({ id: z.string(), name: z.string().nullable().optional() }).passthrough() }).passthrough();
const auditSchema = z.object({
  items: z.array(z.object({
    at: z.string(), action: z.string(),
    actor: z.object({ kind: z.string(), user_id: z.string().nullable().optional(), name: z.string().nullable().optional() }).passthrough(),
    target: z.object({ type: z.string() }).passthrough(),
  }).passthrough()),
}).passthrough();

type AuditItem = z.infer<typeof auditSchema>["items"][number];

const orgApi = (stand: DemoStand): string => `/api/v1/orgs/${stand.organization}`;

test.describe.configure({ mode: "serial" });

const email = `audit-admin-${randomUUID()}@example.com`;

// A hook of its own time: a journey that ran out of the test's time still leaves the demo organization as it was.
test.afterAll(async ({ browser }) => {
  await asDemoOwner(browser, ({ request }) => removeFromDemo(request, demoStand(), email));
});

/** The newest `member.invited` of this user since `since`, as listAuditEvents answers it. */
async function invitedEntry(request: APIRequestContext, stand: DemoStand, userId: string, since: number): Promise<AuditItem> {
  let found: AuditItem | undefined;
  await expect.poll(async () => {
    const response = await request.get(`${orgApi(stand)}/audit`);
    if (response.status() !== 200) throw new Error(`listAuditEvents HTTP ${response.status()}`);
    found = auditSchema.parse(await response.json()).items.find((item) =>
      item.action === "member.invited" && item.actor.user_id === userId && Date.parse(item.at) >= since - CLOCK_SKEW_MS);
    return found !== undefined;
  }, { timeout: AUDIT_TIMEOUT_MS, message: "listAuditEvents has the owner's member.invited" }).toBe(true);
  if (found === undefined) throw new Error("member.invited was not found");
  return found;
}

/** From the organization's settings to the journal: the entry of `entry.at` in words, without the invited address. */
async function expectOwnerJournal(page: Page, stand: DemoStand, entry: AuditItem, actorLine: string, email: string): Promise<void> {
  await page.goto(`/o/${stand.organization}/settings`);
  await page.getByRole("link", { name: "Открыть журнал аудита", exact: true }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Журнал аудита" })).toBeVisible();
  // The page's h1 is the only heading of that name (S8: no h2 of the same words under it).
  await expect(page.getByRole("heading", { name: "Журнал аудита" })).toHaveCount(1);
  const shown = page.getByRole("region", { name: "Журнал аудита" }).getByRole("listitem")
    .filter({ has: page.locator(`time[datetime="${entry.at}"]`) }).filter({ hasText: "Приглашён участник" });
  await expect(shown).toHaveCount(1);
  await expect(shown).toContainText(actorLine);
  await expect(shown).toContainText("Объект: Приглашение");
  await expect(shown).not.toContainText(email);
  await expectNoAxeViolations(page, "the owner's audit journal");
}

/** An admin: no link in the settings, «Недостаточно прав» on the journal's page and no listAuditEvents sent. */
async function expectAdminForbidden(admin: Page, stand: DemoStand): Promise<void> {
  const auditRequests: string[] = [];
  admin.on("request", (request) => { if (new URL(request.url()).pathname === `${orgApi(stand)}/audit`) auditRequests.push(request.url()); });
  await admin.goto(`/o/${stand.organization}/settings`);
  await expect(admin.getByLabel("Название организации")).toBeVisible();
  await expect(admin.getByRole("link", { name: "Открыть журнал аудита", exact: true })).toHaveCount(0);
  await admin.goto(`/o/${stand.organization}/settings/audit`);
  await expect(admin.getByRole("heading", { level: 1, name: "Журнал аудита" })).toBeVisible();
  await expect(admin.getByText("Недостаточно прав", { exact: true })).toBeVisible();
  await expect(admin.getByText("Приглашён участник")).toHaveCount(0);
  expect(auditRequests, "an admin never asks listAuditEvents").toEqual([]);
  await expectNoAxeViolations(admin, "the audit journal of an admin");
}

test("live audit: the owner's member.invited under the owner's name; an admin gets «Недостаточно прав»; axe", async ({ browser, page, baseURL }) => {
  if (baseURL === undefined) throw new Error("playwright.live.config.ts sets no baseURL");
  const stand = demoStand();
  await useDemoSession(page);
  const session = await page.request.get("/api/session");
  expect(session.status(), "getSession").toBe(200);
  const owner = sessionSchema.parse(await session.json()).user;
  const adminContext = await browser.newContext({ baseURL, ignoreHTTPSErrors: true });
  try {
    const since = Date.now();
    // The setup's login left no step-up: the owner answers one here.
    expect(await inviteToDemo(page, stand, email, "admin"), "the admin invitation asks for the owner's password").toBe(true);
    const admin = await adminContext.newPage();
    await acceptInvitation(admin, mailpitMail(adminContext.request, baseURL), stand, email);

    const entry = await invitedEntry(page.request, stand, owner.id, since);
    expect(entry.target.type).toBe("invitation");
    const ownerName = entry.actor.name ?? USER_ACTOR;
    expect(ownerName, "the name is the owner's own, put in on reading").toBe(owner.name ?? USER_ACTOR);

    await expectOwnerJournal(page, stand, entry, `Кто: ${ownerName}`, email);

    await expectAdminForbidden(admin, stand);
  } finally {
    await adminContext.close();
  }
});
