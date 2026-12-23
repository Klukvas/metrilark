import { randomUUID } from "node:crypto";
import { expect, test, type Browser, type Page } from "@playwright/test";
import { z } from "zod";

import { expectNoAxeViolations } from "../e2e-shared/goals-live-flow";
import { asDemoOwner, useDemoSession } from "../e2e-shared/live-session";
import { keyStatus, propertyKeysPath, runKey, sendKeys, waitForKeys } from "../e2e-shared/registry-live-flow";
import { demoStand, waitForWatermark, type DemoStand } from "../e2e-shared/report-live-flow";
import { acceptInvitation, answerStepUp, inviteToDemo, MEMBER_PASSWORD, removeFromDemo } from "../e2e-shared/team-live-flow";
import { mailpitMail } from "./mailpit";
import { holdPropertyKey, releasePropertyKey, runRegistryPass } from "./registry-lever";

/**
 * 4-13 S9 live «Ключи свойств» on the local staging stand. Two keys of this
 * run come from the demo site and reach the registry on the stand's registry
 * pass (B1). The owner denies one and allows it again without a password;
 * a hold of that key (B2, C1) shows the banner without the key's name; an
 * admin deletes the other key's data through the lifecycle.md dialog and a
 * step-up, and sees where the deletion is; a viewer reads the registry with
 * no action. The admin and the viewer come from accepted invitations, so
 * only the admin's step-up — and the owner's for the admin invitation when
 * the owner's last one is over 10 minutes old — draws on the run's login
 * budget (`live-session.ts`).
 */

const JOURNEY_TIMEOUT_MS = 360_000;
const DELETION_URL = /[?&]deletion=pdl_[0-9a-z]{26}(?:&|$)/u;
const DELETION_STATES = ["hidden", "purging", "verifying", "completed"] as const;
const HOLD_TEXT = "После восстановления системы из резервной копии один ключ свойства скрыт из отчётов";

const deletionSchema = z.object({ id: z.string(), state: z.enum(DELETION_STATES), keys: z.array(z.string()) }).passthrough();

const keptKey = runKey();
const deletedKey = runKey();
const run = randomUUID();
const adminEmail = `registry-admin-${run}@example.com`;
const viewerEmail = `registry-viewer-${run}@example.com`;
let isKeyHeld = false;

test.describe.configure({ mode: "serial", timeout: JOURNEY_TIMEOUT_MS });

test.beforeAll(async ({ browser }) => {
  const stand = demoStand();
  const acceptedBy = await sendKeys(browser, stand, [keptKey, deletedKey]);
  // The pass reads ClickHouse: the keys are there once the watermark passes their event.
  await asDemoOwner(browser, ({ request }) => waitForWatermark(request, stand, acceptedBy));
  await runRegistryPass();
  await asDemoOwner(browser, ({ request }) => waitForKeys(request, stand, [keptKey, deletedKey]));
});

// Hooks of their own time: a journey that ran out of the test's time still leaves the demo organization as it was.
test.afterAll(async ({ browser }) => {
  const stand = demoStand();
  if (isKeyHeld) await releasePropertyKey(stand.project, keptKey);
  await asDemoOwner(browser, async ({ request }) => {
    await removeFromDemo(request, stand, adminEmail);
    await removeFromDemo(request, stand, viewerEmail);
  });
});

const rowOf = (page: Page, key: string) => page.getByRole("region", { name: "Ключи свойств" }).getByRole("row").filter({ has: page.getByRole("rowheader", { name: key, exact: true }) });

/** A member of `role` from an accepted invitation, in a context of its own on the registry. */
async function memberPage(browser: Browser, owner: Page, stand: DemoStand, email: string, role: "admin" | "viewer"): Promise<Page> {
  const { baseURL } = test.info().project.use;
  if (baseURL === undefined) throw new Error("playwright.live.config.ts sets no baseURL");
  await inviteToDemo(owner, stand, email, role);
  const context = await browser.newContext({ baseURL, ignoreHTTPSErrors: true });
  const member = await context.newPage();
  await acceptInvitation(member, mailpitMail(context.request, baseURL), stand, email);
  await member.goto(propertyKeysPath(stand));
  await expect(rowOf(member, keptKey)).toHaveCount(1);
  return member;
}

test("live registry: the run's key appears; the owner denies and allows it again without a password; axe", async ({ page }) => {
  const stand = demoStand();
  await useDemoSession(page);
  await page.goto(propertyKeysPath(stand));
  await expect(page.getByRole("heading", { level: 1, name: "Ключи свойств" })).toBeVisible();
  const row = rowOf(page, keptKey);
  await expect(row).toContainText("Разрешён");
  await expectNoAxeViolations(page, "the registry of the owner");

  await row.getByRole("button", { name: `Запретить: ${keptKey}`, exact: true }).click();
  await expect(row).toContainText("Запрещён вручную");
  await expect(page.getByRole("dialog", { name: "Подтвердите действие" })).toHaveCount(0);
  expect(await keyStatus(page.request, stand, keptKey)).toBe("denied");

  await row.getByRole("button", { name: `Снять запрет: ${keptKey}`, exact: true }).click();
  await expect(row.getByRole("button", { name: `Запретить: ${keptKey}`, exact: true })).toBeVisible();
  await expect(row).toContainText("Разрешён");
  await expect(page.getByRole("dialog", { name: "Подтвердите действие" })).toHaveCount(0);
  expect(await keyStatus(page.request, stand, keptKey)).toBe("allowed");
});

test("live registry: a held key leaves the list under a banner that names no key; it comes back on release", async ({ page }) => {
  const stand = demoStand();
  await useDemoSession(page);
  await holdPropertyKey(stand.project, keptKey);
  isKeyHeld = true;
  await page.goto(propertyKeysPath(stand));
  const banner = page.getByRole("note", { name: "Ключ свойства на проверке" });
  await expect(banner).toContainText(HOLD_TEXT);
  await expect(banner).not.toContainText(keptKey);
  await expect(banner).not.toContainText(/удал/iu);
  await expect(rowOf(page, deletedKey)).toHaveCount(1);
  await expect(rowOf(page, keptKey)).toHaveCount(0);
  await expectNoAxeViolations(page, "the registry with a held key");

  await releasePropertyKey(stand.project, keptKey);
  isKeyHeld = false;
  await page.reload();
  await expect(rowOf(page, keptKey)).toHaveCount(1);
  await expect(banner).toHaveCount(0);
});

test("live registry: an admin deletes a key's data — the lifecycle.md dialog, a step-up, then where the deletion is", async ({ browser, page }) => {
  const stand = demoStand();
  await useDemoSession(page);
  const admin = await memberPage(browser, page, stand, adminEmail, "admin");
  try {
    await rowOf(admin, deletedKey).getByRole("checkbox", { name: `Выбрать для удаления: ${deletedKey}`, exact: true }).check();
    await admin.getByRole("button", { name: "Удалить данные ключей (1)…", exact: true }).click();
    const dialog = admin.getByRole("dialog", { name: "Удалить данные ключей?" });
    await expect(dialog).toContainText("Ключ скрыт из отчётов сразу и будет удалён из аналитического хранилища в течение 48 часов");
    await expect(dialog).toContainText("Отменить удаление нельзя.");
    await expect(dialog.getByRole("listitem")).toHaveText([deletedKey]);
    await dialog.getByRole("button", { name: "Удалить данные навсегда", exact: true }).click();
    // The admin's session comes from the invitation: it has no step-up yet, so the password is asked.
    await answerStepUp(admin, MEMBER_PASSWORD);
    await expect(dialog).toHaveCount(0);

    await expect(admin).toHaveURL(DELETION_URL);
    const status = admin.getByRole("region", { name: "Удаление данных ключей" });
    await expect(status.locator("[aria-current=step]")).toHaveText(/^(?:✓ )?(?:Ключи скрыты из отчётов|Удаляем из аналитического хранилища|Проверяем, что данные удалены|Удалено)/u);
    const id = new URL(admin.url()).searchParams.get("deletion");
    const answer = await admin.request.get(`/api/v1/orgs/${stand.organization}/projects/${stand.project}/property-deletions/${id ?? ""}`);
    expect(answer.status(), "getPropertyDeletion").toBe(200);
    expect(deletionSchema.parse(await answer.json()).keys).toEqual([deletedKey]);
    await expectNoAxeViolations(admin, "the registry with a key deletion");
  } finally {
    await admin.context().close();
  }
});

test("live registry: a viewer reads the registry without any action; axe", async ({ browser, page }) => {
  const stand = demoStand();
  await useDemoSession(page);
  const viewer = await memberPage(browser, page, stand, viewerEmail, "viewer");
  try {
    const registry = viewer.getByRole("region", { name: "Ключи свойств" });
    await expect(rowOf(viewer, keptKey)).toContainText("Разрешён");
    await expect(registry.getByRole("button")).toHaveCount(0);
    await expect(viewer.getByRole("checkbox")).toHaveCount(0);
    await expectNoAxeViolations(viewer, "the registry of a viewer");
  } finally {
    await viewer.context().close();
  }
});
