import { expect, test, type Page } from "@playwright/test";

/**
 * A member removed from their only organization while its usage is open
 * (live billing spec «a member removed while the usage is open»). The open tab
 * learns it from a session answer with a new `authz_version` and no
 * organizations, or from a 403 `not_member`; whichever comes first, the person
 * is told on «Нет доступа» and not dropped on the create form. A second tab
 * with the same organization open, which only hears the first tab's notice,
 * ends there too.
 */

const ORG = "org_01j3tw4000e00800000000005h";
const BASE_URL = "http://localhost:3107";

async function openUsage(page: Page): Promise<void> {
  await page.goto(`/o/${ORG}/billing`);
  await expect(page.getByRole("heading", { level: 1, name: "Потребление и подписка" })).toBeVisible();
}

/** The owner removes the person: nothing on the open page is reloaded or clicked. */
async function removeFromOrganization(page: Page): Promise<void> {
  await page.context().addCookies([{ name: "mlk_mock_removed", value: "1", url: BASE_URL }]);
}

async function openProjects(page: Page): Promise<void> {
  await page.getByRole("navigation", { name: "Разделы" }).getByRole("link", { name: "Проекты", exact: true }).click();
}

async function expectToldAboutLostAccess(page: Page): Promise<void> {
  await expect(page).toHaveURL(/\/no-access$/u);
  await expect(page.getByRole("heading", { level: 1, name: "Нет доступа к организации" })).toBeVisible();
  await expect(page.getByText("У вас больше нет доступа к этой организации")).toBeVisible();
  await expect(page.locator("body")).not.toContainText("Metrilark Demo");
  // No organization is left: creating one is the way forward.
  await expect(page.getByRole("link", { name: "Создать организацию" })).toBeVisible();
}

test("the session poll comes first (no organization request at all): «Нет доступа», not the create form", async ({ page }) => {
  await page.clock.install();
  await openUsage(page);
  await removeFromOrganization(page);
  // Only the 30 s session poll runs on this page; no organization request can answer 403 first.
  await page.clock.runFor(31_000);
  await expectToldAboutLostAccess(page);
});

test("an organization request after the removal: the same «Нет доступа»", async ({ page }) => {
  await openUsage(page);
  await removeFromOrganization(page);
  await openProjects(page);
  await expectToldAboutLostAccess(page);
});

test("a second tab with the same organization open hears the first one and ends on «Нет доступа» too", async ({ page, context }) => {
  const second = await context.newPage();
  // The second tab polls nothing within the test: only the first tab's notice can move it.
  await second.clock.install();
  await second.goto(`/o/${ORG}/team`);
  await expect(second.getByRole("heading", { name: "Команда", exact: true })).toBeVisible();
  await openUsage(page);
  await removeFromOrganization(page);
  await openProjects(page);
  await expectToldAboutLostAccess(page);
  await expectToldAboutLostAccess(second);
});
