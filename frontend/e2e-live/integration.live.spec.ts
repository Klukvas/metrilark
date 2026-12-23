import { randomUUID } from "node:crypto";
import { createServer, type Server } from "node:http";
import { expect, test, type Browser, type BrowserContext, type Page } from "@playwright/test";

import { withLiveProject } from "../e2e-shared/project-live";
import { acceptedEvents, demoPage, demoStand, ingestResults, newVisitor, waitForReportScreen, type DemoStand } from "../e2e-shared/report-live-flow";
import { useDemoSession } from "../e2e-shared/live-session";

/**
 * 4-03 live connection path on the local staging stand (S8): the demo owner
 * creates a project with the demo site's domain (S6), follows «Подключить
 * сайт», finds the project's own PublicId and the stand's ingest in the plain
 * JS snippet, issues a browser token and opens the site. The dashboard link is
 * https and the demo site plain http on its own port, so the test takes the
 * `#mlk_diag=` fragment from the popup and opens the demo site with it in a
 * visitor's context whose `/demo-config.js` names this project (4-03 R6). The
 * screen reaches «События принимаются» by its own polling; the token is never
 * in its DOM. A second visitor opens a page whose HTML is the snippet copied
 * verbatim, served from loopback like the demo site itself: the browser loads
 * the real tracker from the stand's ingest and checks its SRI. The project is
 * deleted at the end.
 */

const DEMO_DOMAIN = "demo.metrilark.localhost";
/** The token lives 15 minutes; the worker needs well under that to mark it accepted. */
const ACCEPTED_TIMEOUT_MS = 240_000;
// Bounded so a stuck tracker still leaves the test time to delete its project.
const SNIPPET_STEP_TIMEOUT_MS = 30_000;
const TOKEN_FRAGMENT = /#mlk_diag=([A-Za-z0-9_]+)$/;

const screenStatus = (page: Page, name: string) => page.getByRole("main").getByRole("heading", { level: 2, name, exact: true });

/** The demo owner creates the project in «Управление проектами» and follows «Подключить сайт». */
async function createProjectWithDomain(page: Page, stand: DemoStand, name: string): Promise<string> {
  await page.goto(`/o/${stand.organization}/manage-projects`);
  await page.getByLabel("Название проекта", { exact: true }).fill(name);
  await page.getByLabel("Домен сайта (необязательно)").fill(DEMO_DOMAIN);
  await page.getByRole("button", { name: "Создать проект", exact: true }).click();
  const created = page.getByRole("status").filter({ hasText: `Проект «${name}» создан.` });
  const link = created.getByRole("link", { name: "Подключить сайт" });
  const href = await link.getAttribute("href");
  const projectId = /\/p\/(prj_[0-9a-z]{26})\/integration$/.exec(href ?? "")?.[1];
  if (projectId === undefined) throw new Error(`«Подключить сайт» leads to ${href ?? "nothing"}`);
  await link.click();
  await expect(page).toHaveURL(new RegExp(`/o/${stand.organization}/p/${projectId}/integration(?:\\?|$)`));
  return projectId;
}

/** The demo site's config, answered for this project only in this visitor's context. */
async function configureDemoSite(visitor: BrowserContext, stand: DemoStand, publicId: string): Promise<void> {
  const config = JSON.stringify({ endpoint: `${stand.ingestUrl}/v1/events`, project: publicId });
  await visitor.route(demoPage(stand, "/demo-config.js"), (route) => route.fulfill({
    status: 200, contentType: "text/javascript; charset=utf-8", headers: { "Cache-Control": "no-store" }, body: `window.metrilarkDemo = Object.freeze(${config});\n`,
  }));
}

/** «Выдать токен и открыть сайт»: the popup's URL is the only place the token is read from. */
async function issueBrowserToken(page: Page): Promise<string> {
  // The link is https on port 443, which the stand does not serve: answer it here.
  await page.context().route(`https://${DEMO_DOMAIN}/**`, (route) => route.fulfill({ status: 200, contentType: "text/html", body: "<!doctype html><title>site</title>" }));
  const popupOpened = page.context().waitForEvent("page");
  await page.getByRole("button", { name: "Выдать токен и открыть сайт", exact: true }).click();
  const popup = await popupOpened;
  await expect.poll(() => popup.url()).toMatch(TOKEN_FRAGMENT);
  const url = popup.url();
  expect(url.startsWith(`https://${DEMO_DOMAIN}/#mlk_diag=`)).toBe(true);
  // noopener: the site gets no handle back to the dashboard.
  expect(await popup.evaluate(() => window.opener === null)).toBe(true);
  await popup.close();
  return TOKEN_FRAGMENT.exec(url)?.[1] ?? "";
}

/** The token is nowhere a script or an extension of the dashboard could read it back. */
async function expectTokenNowhere(page: Page, token: string): Promise<void> {
  expect(token.length).toBeGreaterThan(0);
  expect(await page.content()).not.toContain(token);
  expect(page.url()).not.toContain(token);
  expect(await page.evaluate(() => JSON.stringify({ ...sessionStorage }) + JSON.stringify({ ...localStorage }))).not.toContain(token);
}

/** A visitor opens the demo site with the token in the fragment, as the popup would on a real site. */
async function visitWithToken(browser: Browser, stand: DemoStand, publicId: string, token: string): Promise<void> {
  const visitor = await newVisitor(browser);
  try {
    await configureDemoSite(visitor, stand, publicId);
    const demo = await visitor.newPage();
    // The SDK sends the token's pageview alone, with the token in `dt`; a refusal of
    // the request (503 of a window being published) is retried by the SDK itself.
    const answers: string[] = [];
    demo.on("console", (message) => { if (message.type() === "error" || message.type() === "warning") answers.push(`console ${message.type()}: ${message.text()}`); });
    demo.on("response", (response) => {
      if (!response.url().startsWith(`${stand.ingestUrl}/v1/events`) || response.request().method() !== "POST") return;
      const query = new URL(response.url()).searchParams;
      const kind = query.has("dt") ? "diagnostic" : "batch";
      // A stale demo config would send another project's PublicId: name it without the token.
      const sender = query.get("pid") === publicId ? "" : ` (pid ${query.get("pid") ?? "none"}, not this project)`;
      void response.text().then((body) => { answers.push(`${kind} ${response.status()}${sender} ${body.slice(0, 300)}`); }, () => undefined);
    });
    demo.on("requestfailed", (request) => { if (request.url().startsWith(stand.ingestUrl)) answers.push(`failed ${request.failure()?.errorText ?? "?"}`); });
    await demo.goto(demoPage(stand, `/#mlk_diag=${token}`));
    try {
      await expect.poll(() => answers.some((answer) => answer.startsWith("diagnostic 202")), { timeout: 60_000 }).toBe(true);
    } catch (error) {
      // The answers are read after the wait: what ingest and the page said is the diagnosis.
      throw new Error(`the diagnostic pageview was not accepted; ingest and the page said: ${JSON.stringify(answers)}`, { cause: error });
    }
    // The SDK takes the token out of the address bar.
    expect(demo.url()).not.toContain(token);
  } finally {
    await visitor.close();
  }
}

/**
 * Serves one page on 127.0.0.1 under the demo domain. Not route.fulfill: a
 * fulfilled document has no address, so Chrome's Local Network Access would
 * refuse its script request to the loopback ingest, which a real site on a
 * public address does not meet.
 */
async function servePage(html: string): Promise<{ server: Server; url: string }> {
  const server = createServer((request, response) => {
    const isPage = request.url === "/verbatim-snippet.html";
    response.writeHead(isPage ? 200 : 404, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" });
    response.end(isPage ? html : "");
  });
  await new Promise<void>((resolve, reject) => { server.once("error", reject); server.listen(0, "127.0.0.1", resolve); });
  const address = server.address();
  if (address === null || typeof address === "string") throw new Error("the snippet page server has no TCP port");
  return { server, url: `http://${DEMO_DOMAIN}:${address.port}/verbatim-snippet.html` };
}

/** A page whose HTML is the snippet as the screen shows it: the real tracker, its SRI checked by the browser. */
async function visitVerbatimSnippet(browser: Browser, stand: DemoStand, snippet: string): Promise<void> {
  const { server, url: page } = await servePage(`<!doctype html>\n<html lang="en"><head><meta charset="utf-8"><title>snippet</title>\n${snippet}\n</head><body><p>snippet</p></body></html>\n`);
  const visitor = await newVisitor(browser);
  try {
    const demo = await visitor.newPage();
    const consoleErrors: string[] = [];
    demo.on("console", (message) => { if (message.type() === "error") consoleErrors.push(message.text()); });
    // What happened to the tracker request is the diagnosis when the script never runs.
    const tracker: string[] = [];
    const isTracker = (url: string): boolean => url.startsWith(`${stand.ingestUrl}/js/v`) && url.endsWith("/script.js");
    demo.on("request", (request) => { if (isTracker(request.url())) tracker.push("requested"); });
    demo.on("response", (response) => { if (isTracker(response.url())) tracker.push(`answered ${response.status()}`); });
    demo.on("requestfailed", (request) => { if (isTracker(request.url())) tracker.push(`failed ${request.failure()?.errorText ?? "?"}`); });
    const collected = ingestResults(demo, stand);
    try {
      // "commit": an async script that never answers would hold the load event forever.
      await demo.goto(page, { waitUntil: "commit", timeout: SNIPPET_STEP_TIMEOUT_MS });
      await expect.poll(() => tracker.some((entry) => entry.startsWith("answered ")), { timeout: SNIPPET_STEP_TIMEOUT_MS }).toBe(true);
      expect(tracker).toContain("answered 200");
      await demo.waitForFunction(() => "metrilark" in window, undefined, { timeout: SNIPPET_STEP_TIMEOUT_MS });
    } catch (error) {
      throw new Error(`the snippet's tracker did not run; tracker: ${JSON.stringify(tracker)}, console errors: ${JSON.stringify(consoleErrors)}`, { cause: error });
    }
    await acceptedEvents(collected, 1);
    expect(consoleErrors.filter((text) => /integrity|digest/i.test(text))).toEqual([]);
  } finally {
    await visitor.close();
    server.closeAllConnections();
    await new Promise<void>((resolve) => { server.close(() => resolve()); });
  }
}

test("live connection: a new project with the demo domain reaches «События принимаются» through a diagnostic token", async ({ browser, page }) => {
  test.setTimeout(600_000);
  const stand = demoStand();
  await useDemoSession(page);
  const projectId = await createProjectWithDomain(page, stand, `Подключение ${randomUUID().slice(0, 8)}`);
  await withLiveProject(page.request, stand, projectId, async () => {
    await waitForReportScreen(page, "Подключение и диагностика");
    await expect(screenStatus(page, "Проверок ещё не было")).toBeVisible();
    await expect(page.getByRole("main").getByRole("alert")).toHaveCount(0);
    await expect(page.getByText(/Адрес приёма событий не настроен/)).toHaveCount(0);

    await expect(page.getByRole("radio", { name: "Production" })).toBeChecked();
    await expect(page.getByRole("radio", { name: "Обычный JS", exact: true })).toHaveAttribute("aria-checked", "true");
    const publicId = (await page.getByTestId("environment-public-id").textContent()) ?? "";
    expect(publicId).toMatch(/^mlk_prod_pk_[0-9a-z]{33}$/);
    const snippet = (await page.getByTestId("snippet-code").textContent()) ?? "";
    expect(snippet).toContain(`data-project="${publicId}"`);
    expect(snippet).toContain(`data-endpoint="${stand.ingestUrl}/v1/events"`);
    expect(snippet).toContain(`src="${stand.ingestUrl}/js/v`);

    const token = await issueBrowserToken(page);
    await expect(page.getByText(/^Браузер: ждём событие до \d\d:\d\d\.$/)).toBeVisible();
    await visitWithToken(browser, stand, publicId, token);
    await expect(screenStatus(page, "События принимаются")).toBeVisible({ timeout: ACCEPTED_TIMEOUT_MS });
    await expectTokenNowhere(page, token);

    await visitVerbatimSnippet(browser, stand, snippet);
    await expectTokenNowhere(page, token);
  });
});
