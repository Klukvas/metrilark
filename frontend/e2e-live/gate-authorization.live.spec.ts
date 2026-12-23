import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";
import { createGateOrganization, createGateProject, gateGet, registerGateOwner } from "../e2e-shared/gate-fixtures";
import { completeGateStepUp, gateAuthorization, observeGateAuthorization, inviteGateAdmin } from "../e2e-shared/gate-authorization-fixtures";
import { gateRequireSidebarPrefetchEvidence, gateSidebarPrefetchEvidence, runGateTenantSession } from "../e2e-shared/gate-tenant-session";

// Pinned Playwright otherwise writes an automatic ARIA error-context artifact,
// even with trace/screenshot/video disabled. Token-page failures stay text-only.
process.env.PLAYWRIGHT_NO_COPY_PROMPT = "1";

test("stage1-gate: real link hover and prefetch never load another organization's tenant data", async ({ browser, page, request, baseURL }, testInfo) => {
  const origin = baseURL ?? "https://app.metrilark.localhost:8443";
  // Subscribe before registerGateOwner performs the first navigation in A.
  await runGateTenantSession(page.context(), origin, async () => {
    const owner = await registerGateOwner(page, request, origin);
    const first = await createGateOrganization(page, `Prefetch A ${owner.suffix}`);
    const alpha = await createGateProject(page, first, `Prefetch alpha ${owner.suffix}`);
    const foreignContext = await browser.newContext({ baseURL: origin, ignoreHTTPSErrors: true });
    let second;
    let foreign;
    let foreignEmail;
    try {
      const foreignPage = await foreignContext.newPage();
      const foreignOwner = await registerGateOwner(foreignPage, request, origin);
      foreignEmail = foreignOwner.email;
      second = await createGateOrganization(foreignPage, `Prefetch B ${foreignOwner.suffix}`);
      foreign = await createGateProject(foreignPage, second, `Foreign marker ${foreignOwner.suffix}`);
      // Warm the real B representation before testing A's cache/prefetch boundary.
      await foreignPage.goto(`${second.path}/p/${foreign.id}/settings`);
      await expect(foreignPage.getByRole("heading", { name: "Настройки проекта", exact: true })).toBeVisible();
      await expect(foreignPage.getByRole("heading", { name: foreign.name, exact: true })).toBeVisible();
      expect((await gateAuthorization(foreignPage, first)).role).toBeNull();
    } finally {
      await foreignContext.close();
    }
    // Neither owner is a member of the other fixture tenant.
    expect((await gateAuthorization(page, second)).role).toBeNull();
    return { owner, first, alpha, second, foreign, foreignEmail };
  }, async ({ owner, first, alpha, second, foreign, foreignEmail }, tenantResponses, traffic) => {
    const switcherSource = readFileSync(new URL("../src/components/shell/org-switcher.tsx", import.meta.url), "utf8");
    expect(switcherSource).not.toMatch(/from ["']next\/link["']/);
    expect(switcherSource).toMatch(/<a\s+href=\{item.href\}/);
    expect(switcherSource).not.toMatch(/<Link\b|prefetch=/);
    const nextLinkSource = readFileSync(new URL("../src/components/shell/sidebar-nav.tsx", import.meta.url), "utf8");
    expect(nextLinkSource).toMatch(/from ["']next\/link["']/);
    expect(nextLinkSource).toMatch(/<Link\s/);
    expect(nextLinkSource).not.toMatch(/prefetch\s*=/);
    const nextConfigSource = readFileSync(new URL("../next.config.ts", import.meta.url), "utf8");
    await page.goto(`${first.path}/p/${alpha.id}/overview`);
    await expect(page.getByRole("button", { name: `Проект: ${alpha.name}`, exact: true })).toBeVisible();
    await page.getByRole("button", { name: `Организация: ${first.name}`, exact: true }).click();
    const ownOrganizationLink = page.getByRole("link", { name: first.name, exact: true });
    await expect(ownOrganizationLink).toHaveAttribute("href", `${first.path}/projects`);
    expect(await ownOrganizationLink.evaluate((node) => node.tagName)).toBe("A");
    await expect(page.getByRole("link", { name: second.name, exact: true })).toHaveCount(0);
    await ownOrganizationLink.hover();
    await page.getByRole("button", { name: `Организация: ${first.name}`, exact: true }).click();
    await page.getByRole("link", { name: "Команда", exact: true }).hover();
    // Let Next's real hover/viewport prefetch scheduler run. The session route
    // handler only fetches and fulfills the unchanged server bytes; it never
    // issues, blocks or rewrites a prefetch.
    await page.waitForTimeout(1500);
    await page.getByRole("link", { name: "Команда", exact: true }).click();
    await expect(page.getByRole("heading", { name: "Команда", exact: true })).toBeVisible();
    await expect(page.getByText(owner.email, { exact: true })).toBeVisible();
    // Freeze the observation window before collecting the results.
    const allResponses = await tenantResponses.finish([second.id, second.name, foreign.id, foreign.name, foreignEmail]);
    const responses = allResponses.filter((entry) => entry.path === first.path || entry.path.startsWith(`${first.path}/`)
      || entry.path === "/account" || entry.path === `/api/v1/orgs/${first.id}` || entry.path.startsWith(`/api/v1/orgs/${first.id}/`));
    const sidebarPaths = new Set([`${first.path}/projects`, `${first.path}/manage-projects`, `${first.path}/team`, `${first.path}/settings`, "/account",
      ...["overview", "integration", "settings"].map((screen) => `${first.path}/p/${alpha.id}/${screen}`)]);
    const prefetch = gateSidebarPrefetchEvidence(sidebarPaths, traffic, allResponses);
    if (prefetch.status === "NONE_OBSERVED") testInfo.annotations.push({ type: "incomplete-prefetch-evidence", description: `INCOMPLETE FAIL: ${prefetch.qualification}` });
    const counts = { html: responses.filter((entry) => entry.kind === "html").length, rsc: responses.filter((entry) => entry.kind === "rsc").length,
      api: responses.filter((entry) => entry.kind === "api").length, prefetch: responses.filter((entry) => entry.prefetch).length };
    await testInfo.attach("tenant-network-summary", { body: JSON.stringify({ organizationLinks: "plain anchors; no NextLink prefetch by source and DOM", observationWindow: "entire A BrowserContext, before first registration navigation through team visit", eligibleNextLinkSurfaces: [...sidebarPaths], sidebarSource: "default next/link prefetch (no explicit prefetch override)", dynamicStaleTimeZero: /staleTimes:\s*\{\s*dynamic:\s*0\s*\}/.test(nextConfigSource), prefetch, requests: traffic, responses, allResponses, observations: Object.fromEntries(Object.entries(counts).map(([kind, count]) => [kind, { count, cacheEvidence: count > 0 ? "observed-headers-checked" : "NOT_OBSERVED" }])) }), contentType: "application/json" });
    gateRequireSidebarPrefetchEvidence(prefetch);
    expect(traffic.some((entry) => entry.path === `${first.path}/team`)).toBe(true);
    expect(traffic.filter((entry) => entry.path === second.path || entry.path.startsWith(`${second.path}/`)
      || entry.path === `/api/v1/orgs/${second.id}` || entry.path.startsWith(`/api/v1/orgs/${second.id}/`))).toEqual([]);
    expect(counts.html, "a real HTML navigation response must be observed").toBeGreaterThan(0);
    for (const response of allResponses) {
      expect(response.problems, `${response.kind} headers at ${response.path}`).toEqual([]);
      expect(response.bodyProblems, `tenant body at ${response.path} (HTTP ${response.status})`).toEqual([]);
    }
    await expect(page.locator("#content")).not.toContainText(foreign.name);
  });
});

test("stage1-gate: independent owner demotes an open admin tab and protected data clears within 60 seconds", async ({ browser, page: ownerPage, request, baseURL }, testInfo) => {
  const origin = baseURL ?? "https://app.metrilark.localhost:8443";
  const owner = await registerGateOwner(ownerPage, request, origin);
  const org = await createGateOrganization(ownerPage, `Demotion ${owner.suffix}`);
  const project = await createGateProject(ownerPage, org, `Demotion project ${owner.suffix}`);
  const keyName = `Admin protected key ${owner.suffix}`;
  await ownerPage.goto(`${org.path}/p/${project.id}/settings`);
  await ownerPage.getByRole("button", { name: "Выпустить ключ", exact: true }).click();
  await ownerPage.getByLabel("Название ключа", { exact: true }).fill(keyName);
  await ownerPage.getByRole("button", { name: "Создать ключ", exact: true }).click();
  await completeGateStepUp(ownerPage, owner.password);
  // Never read or attach the one-time secret.
  await ownerPage.getByRole("button", { name: "Я сохранил ключ", exact: true }).click();
  await expect(ownerPage.getByRole("heading", { name: keyName, exact: true })).toBeVisible();
  const memberContext = await browser.newContext({ baseURL: origin, ignoreHTTPSErrors: true });
  try {
    const memberPage = await memberContext.newPage();
    const email = await inviteGateAdmin(ownerPage, memberPage, request, org, origin);
    const protectedPath = `${org.path}/p/${project.id}/settings`;
    const keysPath = `/api/v1/orgs/${org.id}/projects/${project.id}/keys`;
    const authorization = observeGateAuthorization(memberPage, org);
    await memberPage.goto(protectedPath);
    await expect(memberPage.getByRole("heading", { name: keyName, exact: true })).toBeVisible();
    expect(await gateGet(memberPage, keysPath)).toEqual({ status: 200 });
    await expect.poll(async () => (await authorization.read()).some((entry) => entry.role === "admin")).toBe(true);
    const before = (await authorization.read()).find((entry) => entry.role === "admin");
    if (!before) throw new Error("Application session admin baseline not observed");
    await ownerPage.goto(`${org.path}/team`);
    const row = ownerPage.getByRole("row").filter({ hasText: email });
    await row.getByRole("combobox", { name: `Роль ${email}`, exact: true }).selectOption("viewer");
    await memberPage.bringToFront();
    const updated = ownerPage.waitForResponse((response) => response.request().method() === "PATCH"
      && new URL(response.url()).pathname.startsWith(`/api/v1/orgs/${org.id}/members/`));
    // Observe the watcher's actual full navigation. No refresh, focus event,
    // synthetic BroadcastChannel notice or query invalidation repairs the tab.
    const accessChanged = memberPage.waitForRequest((request) => request.isNavigationRequest()
      && request.resourceType() === "document" && new URL(request.url()).pathname === "/", { timeout: 60_000 }).catch(() => null);
    const changedAt = Date.now();
    await row.getByRole("button", { name: "Сохранить роль", exact: true }).click();
    expect((await updated).status()).toBe(200);
    const accessChangedRequest = await accessChanged;
    expect(accessChangedRequest, "watcher issues actual access_changed document navigation").not.toBeNull();
    expect(accessChangedRequest?.frame()).toBe(memberPage.mainFrame());
    await expect(memberPage).toHaveURL(`${origin}${org.path}/projects`, { timeout: Math.max(1, 60_000 - (Date.now() - changedAt)) });
    await expect(memberPage.locator("body")).not.toContainText(keyName, { timeout: Math.max(1, 60_000 - (Date.now() - changedAt)) });
    const sessions = await authorization.read();
    authorization.stop();
    const after = sessions.find((entry) => entry.role === "viewer" && entry.version > before.version);
    expect(after, "application's real session poll observes increased server authz_version and viewer role").toBeDefined();
    const elapsedMs = Date.now() - changedAt;
    expect(elapsedMs).toBeLessThanOrEqual(60_000);
    expect(await gateGet(memberPage, keysPath)).toEqual({ status: 403, code: "insufficient_role" });
    await testInfo.attach("demotion-authorization-summary", { body: JSON.stringify({ before, after, sessions, elapsedMs, accessChangedDocumentNavigation: true }), contentType: "application/json" });
    // Revisiting the previous protected screen must not resurrect cached keys.
    await memberPage.goBack();
    await expect(memberPage.locator("body")).not.toContainText(keyName);
    await memberPage.goto(protectedPath);
    await expect(memberPage.getByRole("alert").filter({ hasText: "Недостаточно прав" })).toBeVisible();
    await expect(memberPage.locator("body")).not.toContainText(keyName);
    expect(await gateGet(memberPage, keysPath)).toEqual({ status: 403, code: "insufficient_role" });
  } finally {
    await memberContext.close();
  }
});
