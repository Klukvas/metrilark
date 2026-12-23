import { expect, test, type Page } from "@playwright/test";
import { z } from "zod";

import { expectNoAxeViolations } from "../e2e-shared/goals-live-flow";
import { useDemoSession } from "../e2e-shared/live-session";
import { propertyKeysPath } from "../e2e-shared/registry-live-flow";
import { realtimePath } from "../e2e-shared/realtime-live-flow";
import { demoStand, overviewPath, type DemoStand } from "../e2e-shared/report-live-flow";
import { holdOrganization, holdProject, releaseOrganization, releaseProject } from "./registry-lever";

/**
 * 4-13 S9 live registry holds (lifecycle.md «на удержании после
 * восстановления») on the local staging stand: the stand's lever (B2) opens
 * a `registry_hold` of the demo project, then of the demo organization, as a
 * restore leaves it. The screens show the hold screen instead of the data —
 * no project name, no word about deletion — and the API answers the entity's
 * 409; after the release the same screens show their data again. Nothing is
 * sent to ingest while a hold is open, and afterAll releases whatever a
 * failed journey left held, so the next journeys see the demo as it was.
 */

const PROJECT_HOLD = /^Проект временно недоступен: после восстановления системы из резервной копии/u;
const ORGANIZATION_HOLD = /^Организация временно недоступна: после восстановления системы из резервной копии/u;

const projectSchema = z.object({ name: z.string() }).passthrough();
const errorSchema = z.object({ code: z.string() }).passthrough();

type Screen = {
  readonly name: string;
  readonly path: (stand: DemoStand) => string;
  readonly hasData: (page: Page) => Promise<void>;
  /** The service screens (4-13 S7) hide the context bar too; a report keeps its project picker above the hold screen. */
  readonly hidesProjectName: boolean;
};

/** The project's screens and what each shows when the data is there. */
const PROJECT_SCREENS: readonly Screen[] = [
  {
    name: "overview", path: (stand) => `${overviewPath(stand)}?period=7d`, hidesProjectName: false,
    hasData: async (page) => { await expect(page.getByRole("region", { name: "Источники", exact: true })).toBeVisible(); },
  },
  {
    name: "realtime", path: realtimePath, hidesProjectName: true,
    hasData: async (page) => { await expect(page.getByRole("heading", { level: 2, name: "Просмотры за 30 минут" })).toBeVisible(); },
  },
  {
    name: "property keys", path: propertyKeysPath, hidesProjectName: true,
    hasData: async (page) => { await expect(page.getByRole("region", { name: "Ключи свойств" }).getByRole("rowheader").first()).toBeVisible(); },
  },
];

const auditPath = (stand: DemoStand): string => `/o/${stand.organization}/settings/audit`;
const auditEntries = (page: Page) => page.getByRole("region", { name: "Журнал аудита" }).getByRole("listitem");

let isProjectHeld = false;
let isOrganizationHeld = false;

test.describe.configure({ mode: "serial" });

test.beforeEach(async ({ page }) => {
  await useDemoSession(page);
});

test.afterAll(async () => {
  const stand = demoStand();
  if (isProjectHeld) await releaseProject(stand.project);
  if (isOrganizationHeld) await releaseOrganization(stand.organization);
});

/** The hold screen in place of the data: its text, no word about deletion and, unless null, no project name. */
async function expectHoldScreen(page: Page, text: RegExp, hiddenName: string | null): Promise<void> {
  const main = page.getByRole("main");
  await expect(main.getByRole("status").filter({ hasText: text })).toBeVisible();
  await expect(main).not.toContainText(/удал/iu);
  if (hiddenName !== null) await expect(main).not.toContainText(hiddenName);
}

async function projectName(page: Page, stand: DemoStand): Promise<string> {
  const answer = await page.request.get(`/api/v1/orgs/${stand.organization}/projects/${stand.project}`);
  expect(answer.status(), "getProject").toBe(200);
  return projectSchema.parse(await answer.json()).name;
}

async function expectConflict(page: Page, path: string, code: string): Promise<void> {
  const answer = await page.request.get(path);
  expect(answer.status(), `${path} on hold`).toBe(409);
  expect(errorSchema.parse(await answer.json()).code).toBe(code);
}

test("live hold: a project on hold shows the hold screen instead of its data; the release brings the data back; axe", async ({ page }) => {
  const stand = demoStand();
  const name = await projectName(page, stand);
  await holdProject(stand.project);
  isProjectHeld = true;
  for (const screen of PROJECT_SCREENS) {
    await page.goto(screen.path(stand));
    await expectHoldScreen(page, PROJECT_HOLD, screen.hidesProjectName ? name : null);
  }
  await expectNoAxeViolations(page, "the hold screen of a project");
  await expectConflict(page, `/api/v1/orgs/${stand.organization}/projects/${stand.project}/properties?environment=production`, "project_deleting");

  await releaseProject(stand.project);
  isProjectHeld = false;
  for (const screen of PROJECT_SCREENS) {
    await page.goto(screen.path(stand));
    await screen.hasData(page);
    await expect(page.getByRole("main")).not.toContainText(PROJECT_HOLD);
  }
});

test("live hold: an organization on hold closes its journal and its projects; the release brings them back; axe", async ({ page }) => {
  const stand = demoStand();
  const name = await projectName(page, stand);
  await page.goto(auditPath(stand));
  await expect(auditEntries(page).first()).toBeVisible();

  await holdOrganization(stand.organization);
  isOrganizationHeld = true;
  await page.goto(auditPath(stand));
  await expectHoldScreen(page, ORGANIZATION_HOLD, name);
  await expect(auditEntries(page)).toHaveCount(0);
  await expectNoAxeViolations(page, "the hold screen of an organization");
  await page.goto(realtimePath(stand));
  await expectHoldScreen(page, ORGANIZATION_HOLD, name);
  await expectConflict(page, `/api/v1/orgs/${stand.organization}/projects/${stand.project}/properties?environment=production`, "organization_deleting");

  await releaseOrganization(stand.organization);
  isOrganizationHeld = false;
  await page.goto(auditPath(stand));
  await expect(auditEntries(page).first()).toBeVisible();
  await page.goto(realtimePath(stand));
  await expect(page.getByRole("heading", { level: 2, name: "Просмотры за 30 минут" })).toBeVisible();
});
