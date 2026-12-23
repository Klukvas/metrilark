import { randomUUID } from "node:crypto";
import { expect, test } from "@playwright/test";

import { useDemoSession } from "../e2e-shared/live-session";
import {
  createLiveProject,
  deleteLiveProject,
  unsafeHeaders,
} from "../e2e-shared/project-live";
import {
  demoStand,
  overviewPath,
  type DemoStand,
} from "../e2e-shared/report-live-flow";
import {
  acceptInvitation,
  inviteToDemo,
  removeFromDemo,
} from "../e2e-shared/team-live-flow";
import { mailpitMail } from "./mailpit";

/**
 * Stage 4 gate (4-10), the frontend items of the card on the real API of the
 * local staging stand: a project without traffic, a failed report that must
 * not read as zero, the cabinet's cancel of a deletion inside its window, and
 * a member who loses the organization in the middle of a session.
 *
 * The file matches `gate-*.live.spec.ts`, which steps.sh runs in the
 * stage1-gate context phase on a stand without the demo organization; there
 * it skips. It runs on `staging-up.sh` with the demo owner's session.
 */

test.skip(
  !process.env.METRILARK_LIVE_DEMO_EMAIL,
  "needs the demo organization of scripts/dev/staging-up.sh",
);

const REVOCATION_TIMEOUT_MS = 60_000;
const REPORT_API = /\/api\/v1\/orgs\/[^/]+\/projects\/[^/]+\/reports\//;

const projectOverview = (stand: DemoStand, project: string): string =>
  `/o/${stand.organization}/p/${project}/overview`;

test("gate 4: a report that fails reads as an error, never as zero", async ({
  page,
}) => {
  const stand = demoStand();
  await useDemoSession(page);
  await page.route(REPORT_API, (route) =>
    route.fulfill({
      status: 500,
      contentType: "application/json",
      body: JSON.stringify({
        code: "internal",
        message: "gate 4 probe",
        request_id: "gate4",
      }),
    }),
  );
  await page.goto(overviewPath(stand));
  await expect(page.locator("main").getByRole("alert").first()).toBeVisible({
    timeout: 30_000,
  });
});

// One project for both items: the organization may request 5 project deletions a day, and this test spends 2.
test("gate 4: a project without traffic shows its report; its deletion is cancelled in the window through the cabinet", async ({
  page,
}) => {
  const stand = demoStand();
  await useDemoSession(page);
  const project = await createLiveProject(page.request, stand, {
    name: `Gate cancel ${randomUUID().slice(0, 8)}`,
  });
  await page.goto(projectOverview(stand, project.id));
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  await expect(page.getByText("Нет данных за период.").first()).toBeVisible();
  await expect(page.locator("main").getByRole("alert")).toHaveCount(0);

  await deleteLiveProject(page.request, stand, project.id);
  // The customer's path: the projects page lists it under «Проекты в удалении» with a link to its settings.
  await page.goto(`/o/${stand.organization}/projects`);
  const deleting = page.getByRole("region", { name: "Проекты в удалении" });
  const entry = deleting
    .getByRole("listitem")
    .filter({ hasText: project.name });
  await expect(entry.getByText("Удаление запланировано.")).toBeVisible();
  await entry
    .getByRole("link", { name: `Настройки проекта: ${project.name}` })
    .click();
  // Secondary check: the link is the project's own settings page.
  await expect(page).toHaveURL(
    new RegExp(`/o/${stand.organization}/p/${project.id}/settings$`),
  );
  const row = page.locator("main");
  await expect(row.getByText(/Отмена доступна до/)).toBeVisible();
  await row.getByRole("button", { name: "Отменить удаление" }).click();
  // The settings list shows the deletion panel only for a project in deletion: after the cancel the
  // project is active again and its row offers «Удалить проект «name»» (as billing.live.spec.ts checks).
  await expect(
    row.getByRole("button", { name: `Удалить проект «${project.name}»`, exact: true }),
  ).toBeVisible();
  // The session's step-up from deleteLiveProject still holds: the project leaves again.
  const again = await page.request.post(
    `/api/v1/orgs/${stand.organization}/projects/${project.id}/deletion`,
    { headers: await unsafeHeaders(page.request) },
  );
  expect(
    [200, 202],
    `requestProjectDeletion again: ${await again.text()}`,
  ).toContain(again.status());
});

const goalSchemaId = (body: unknown): string => {
  const id = (body as { id?: unknown }).id;
  if (typeof id !== "string" || !/^goal_[0-9a-z]{26}$/.test(id))
    throw new Error("createGoal answered without an id");
  return id;
};

test("gate 4: the source filter and goal live in the URL and survive Back/Forward", async ({
  page,
}) => {
  const stand = demoStand();
  await useDemoSession(page);
  const goals = `/api/v1/orgs/${stand.organization}/projects/${stand.project}/goals`;
  const created = await page.request.post(goals, {
    headers: await unsafeHeaders(page.request),
    data: {
      name: `Gate goal ${randomUUID().slice(0, 8)}`,
      match: { type: "pageview", path: "/gate-4" },
    },
  });
  expect(created.status(), `createGoal: ${await created.text()}`).toBe(201);
  const goal = goalSchemaId(await created.json());
  try {
    const filter = "referrer_source:is:google";
    const reportRequests: string[] = [];
    page.on("request", (request) => {
      if (REPORT_API.test(request.url())) reportRequests.push(request.url());
    });
    await page.goto(
      `${overviewPath(stand)}?goal=${goal}&filter=${encodeURIComponent(filter)}`,
    );
    await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
    const first = new URL(page.url());
    expect(first.searchParams.get("goal")).toBe(goal);
    expect(first.searchParams.getAll("filter")).toEqual([filter]);
    await expect
      .poll(() =>
        reportRequests.some((url) =>
          new URL(url).searchParams.getAll("filter").includes(filter),
        ),
      )
      .toBe(true);

    await page.goto(`/o/${stand.organization}/projects`);
    await page.goBack();
    await expect.poll(() => new URL(page.url()).search).toBe(first.search);
    await page.goForward();
    await expect
      .poll(() => new URL(page.url()).pathname)
      .toBe(`/o/${stand.organization}/projects`);
  } finally {
    const removed = await page.request.delete(`${goals}/${goal}`, {
      headers: await unsafeHeaders(page.request),
    });
    expect(removed.status(), "deleteGoal").toBe(204);
  }
});

test("gate 4: a late answer for the previous environment does not replace the chosen one", async ({
  page,
  browser,
  baseURL,
}) => {
  if (baseURL === undefined)
    throw new Error("playwright.live.config.ts sets no baseURL");
  const stand = demoStand();
  await useDemoSession(page);
  const visibleText = async (target: typeof page): Promise<string> =>
    (await target.locator("main").innerText())
      .replace(/Обработано до[^\n]*/g, "")
      .trim();
  await page.goto(`${overviewPath(stand)}?env=staging`);
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  let delayed = 0;
  await page.route(REPORT_API, async (route) => {
    if (
      new URL(route.request().url()).searchParams.get("environment") !==
      "production"
    )
      return route.continue();
    delayed += 1;
    const response = await route.fetch();
    await new Promise((resolve) => setTimeout(resolve, 4_000));
    await route.fulfill({ response });
  });
  // The radios follow the URL, so `check()` would see the old state for a moment: click, as a user does.
  await page.getByRole("radio", { name: "Production" }).click();
  await expect.poll(() => delayed).toBeGreaterThan(0);
  await page.getByRole("radio", { name: "Staging" }).click();
  await expect.poll(() => delayed).toBeGreaterThan(0);
  await page.waitForTimeout(6_000);
  expect(new URL(page.url()).searchParams.get("env")).toBe("staging");
  await expect(page.getByRole("radio", { name: "Staging" })).toBeChecked();

  const fresh = await browser.newContext({ baseURL, ignoreHTTPSErrors: true });
  try {
    const reference = await fresh.newPage();
    await useDemoSession(reference);
    await reference.goto(`${overviewPath(stand)}?env=staging`);
    await expect(reference.getByRole("heading", { level: 1 })).toBeVisible();
    // The switched page has settled (the late answer came 6 s ago); a fresh staging load must end up the same.
    const settled = await visibleText(page);
    await expect
      .poll(() => visibleText(reference), { timeout: 30_000 })
      .toBe(settled);
  } finally {
    await fresh.close();
  }
});

test("gate 4: «processing delayed» and «no recent events» are told apart on the portfolio", async ({
  page,
}) => {
  const stand = demoStand();
  await useDemoSession(page);
  for (const [status, shown, hidden] of [
    ["processing_delayed", "Обработка задержана", "Нет недавних событий"],
    ["no_recent_events", "Нет недавних событий", "Обработка задержана"],
  ] as const) {
    await page.unrouteAll({ behavior: "wait" });
    // The real portfolio answer of the stand with only the collection status changed.
    await page.route(
      /\/api\/v1\/orgs\/[^/]+\/reports\/portfolio/,
      async (route) => {
        const response = await route.fetch();
        const body = (await response.json()) as {
          projects?: { collection?: { status?: string } }[];
        };
        const projects = (body.projects ?? []).map((project) => ({
          ...project,
          collection: { ...project.collection, status },
        }));
        await route.fulfill({ response, json: { ...body, projects } });
      },
    );
    await page.goto(`/o/${stand.organization}/projects`);
    await expect(page.getByText(shown).first()).toBeVisible();
    await expect(page.getByText(hidden)).toHaveCount(0);
  }
});

test("gate 4: a member removed mid-session leaves the organization and its data", async ({
  browser,
  page,
  baseURL,
}) => {
  if (baseURL === undefined)
    throw new Error("playwright.live.config.ts sets no baseURL");
  const stand = demoStand();
  await useDemoSession(page);
  const email = `gate4-viewer-${randomUUID().slice(0, 8)}@example.test`;
  const memberContext = await browser.newContext({
    baseURL,
    ignoreHTTPSErrors: true,
  });
  try {
    await inviteToDemo(page, stand, email, "viewer");
    const member = await memberContext.newPage();
    await acceptInvitation(
      member,
      mailpitMail(memberContext.request, baseURL),
      stand,
      email,
    );
    await member.goto(overviewPath(stand));
    await expect(member.getByRole("heading", { level: 1 })).toBeVisible();

    await removeFromDemo(page.request, stand, email);

    await expect
      .poll(
        () =>
          new URL(member.url()).pathname.startsWith(`/o/${stand.organization}`),
        {
          timeout: REVOCATION_TIMEOUT_MS,
          message: "the open tab leaves the organization",
        },
      )
      .toBe(false);
    await expect(member.locator("body")).not.toContainText(stand.email);
    const read = await member.request.get(
      `/api/v1/orgs/${stand.organization}/projects`,
    );
    expect(read.status()).toBe(403);
    expect(((await read.json()) as { code?: string }).code).toBe("not_member");
  } finally {
    await memberContext.close();
  }
});
