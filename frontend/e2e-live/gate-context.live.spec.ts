import { expect, test } from "@playwright/test";
import { gateProjectContent } from "../e2e-shared/gate-harness-actions";
import { createGateOrganization, createGateProject, gateGet, inviteGateViewer, registerGateOwner } from "../e2e-shared/gate-fixtures";
import { GATE_ACTION_TIMEOUT } from "../e2e-shared/gate-action-diagnostics";

// Pinned Playwright otherwise writes an automatic ARIA error-context artifact,
// even with trace/screenshot/video disabled. Token-page failures stay text-only.
process.env.PLAYWRIGHT_NO_COPY_PROMPT = "1";

test("stage1-gate: organization and project switches discard the previous context", async ({ page, request, baseURL }) => {
  const origin = baseURL ?? "https://app.metrilark.localhost:8443";
  const owner = await registerGateOwner(page, request, origin);
  const first = await createGateOrganization(page, `Gate A ${owner.suffix}`);
  const alpha = await createGateProject(page, first, `Alpha ${owner.suffix}`);
  const beta = await createGateProject(page, first, `Beta ${owner.suffix}`);
  const second = await createGateOrganization(page, `Gate B ${owner.suffix}`);
  const gamma = await createGateProject(page, second, `Gamma ${owner.suffix}`);
  await page.goto(`${first.path}/p/${alpha.id}/overview`);
  await expect(page.getByRole("button", { name: `Проект: ${alpha.name}`, exact: true })).toBeVisible();
  await expect(gateProjectContent(page, alpha.name)).toBeVisible();
  await page.getByRole("button", { name: `Проект: ${alpha.name}`, exact: true }).click();
  await page.getByRole("link", { name: beta.name, exact: true }).click();
  await expect(page).toHaveURL(new RegExp(`/p/${beta.id}/overview`));
  await expect(page.getByRole("button", { name: `Проект: ${beta.name}`, exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: `Проект: ${alpha.name}`, exact: true })).toHaveCount(0);
  await expect(gateProjectContent(page, alpha.name)).toHaveCount(0);
  await expect(gateProjectContent(page, beta.name)).toBeVisible();
  await page.getByRole("button", { name: `Организация: ${first.name}`, exact: true }).click();
  await page.evaluate(() => { Reflect.set(window, "gatePreviousDocument", true); });
  const documentRequest = page.waitForRequest((request) => request.isNavigationRequest()
    && request.resourceType() === "document" && new URL(request.url()).pathname === `${second.path}/projects`);
  await page.getByRole("link", { name: second.name, exact: true }).click();
  expect((await documentRequest).frame()).toBe(page.mainFrame());
  await page.waitForLoadState("domcontentloaded");
  expect(await page.evaluate(() => Reflect.has(window, "gatePreviousDocument")), "organization switch replaces the JS document").toBe(false);
  await expect(page).toHaveURL(`${origin}${second.path}/projects`, { timeout: GATE_ACTION_TIMEOUT });
  await expect(page.getByRole("button", { name: `Организация: ${second.name}`, exact: true })).toBeVisible();
  await page.getByRole("link", { name: "Управление проектами", exact: true }).click();
  await expect(page.getByRole("heading", { name: gamma.name, exact: true })).toBeVisible();
  await expect(page.getByRole("heading", { name: alpha.name, exact: true })).toHaveCount(0);
  await expect(page.getByRole("heading", { name: beta.name, exact: true })).toHaveCount(0);
});

test("stage1-gate: a second owner context removes membership and the open tab clears within 60 seconds", async ({ browser, page: ownerPage, request, baseURL }) => {
  const origin = baseURL ?? "https://app.metrilark.localhost:8443";
  const owner = await registerGateOwner(ownerPage, request, origin);
  const org = await createGateOrganization(ownerPage, `Revocation ${owner.suffix}`);
  const project = await createGateProject(ownerPage, org, `Private ${owner.suffix}`);
  const memberContext = await browser.newContext({ baseURL: origin, ignoreHTTPSErrors: true });
  try {
    const memberPage = await memberContext.newPage();
    const email = await inviteGateViewer(ownerPage, memberPage, request, org, origin, "bucher");
    await memberPage.goto(`${org.path}/team`);
    await expect(memberPage.getByText(owner.email, { exact: true })).toBeVisible();
    // Baseline the currently visible tab before the independent owner's mutation.
    await memberPage.bringToFront();
    await expect.poll(() => gateGet(memberPage, `/api/v1/orgs/${org.id}/projects/${project.id}`)).toEqual({ status: 200 });
    await ownerPage.goto(`${org.path}/team`);
    const row = ownerPage.getByRole("row").filter({ hasText: email });
    await row.getByRole("button", { name: "Удалить участника", exact: true }).click();
    await memberPage.bringToFront();
    const revokedAt = Date.now();
    const removed = ownerPage.waitForResponse((response) => response.request().method() === "DELETE" && response.url().includes(`/api/v1/orgs/${org.id}/members/`));
    await ownerPage.getByRole("dialog", { name: "Удалить участника?", exact: true }).getByRole("button", { name: "Подтвердить удаление участника", exact: true }).click();
    expect((await removed).status()).toBe(204);
    // No reload, navigation, focus event or client-side invalidation is injected.
    const remaining = Math.max(1, 60_000 - (Date.now() - revokedAt));
    await expect.poll(() => new URL(memberPage.url()).pathname, { timeout: remaining }).not.toMatch(new RegExp(`^${org.path}(?:/|$)`));
    await expect(memberPage.locator("body")).not.toContainText(owner.email);
    await expect(memberPage.locator("body")).not.toContainText(project.name);
    expect(Date.now() - revokedAt).toBeLessThanOrEqual(60_000);
    expect(await gateGet(memberPage, `/api/v1/orgs/${org.id}/projects`)).toEqual({ status: 403, code: "not_member" });
    await memberPage.goBack();
    await expect(memberPage.locator("body")).not.toContainText(owner.email);
  } finally {
    await memberContext.close();
  }
});

test("stage1-gate: forbidden management data is distinct from a legitimate empty list", async ({ browser, page, request, baseURL }) => {
  const origin = baseURL ?? "https://app.metrilark.localhost:8443";
  const owner = await registerGateOwner(page, request, origin);
  const org = await createGateOrganization(page, `Empty ${owner.suffix}`);
  await expect(page.getByText("Проектов пока нет. Создайте первый проект выше.", { exact: true })).toBeVisible();
  const memberContext = await browser.newContext({ baseURL: origin, ignoreHTTPSErrors: true });
  try {
    const viewer = await memberContext.newPage();
    await inviteGateViewer(page, viewer, request, org, origin, "mixed-cyrillic-latin");
    await viewer.goto(`${org.path}/manage-projects`);
    await expect(viewer.getByText("Проектов пока нет. Попросите владельца или администратора создать проект.", { exact: true })).toBeVisible();
    const project = await createGateProject(page, org, `Empty keys ${owner.suffix}`);
    await page.goto(`${org.path}/p/${project.id}/settings`);
    await expect(page.getByText("Ключей пока нет. Выпустите ключ для серверного сервиса выше.", { exact: true })).toBeVisible();
    await viewer.goto(`${org.path}/p/${project.id}/settings`);
    await expect(viewer.getByRole("alert").filter({ hasText: "Недостаточно прав" })).toBeVisible();
    await expect(viewer.getByText(/Ключей пока нет|Пока ничего нет/)).toHaveCount(0);
    expect(await gateGet(viewer, `/api/v1/orgs/${org.id}/projects/${project.id}/keys`)).toEqual({ status: 403, code: "insufficient_role" });
  } finally {
    await memberContext.close();
  }
});
