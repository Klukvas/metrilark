import { randomBytes } from "node:crypto";
import { expect, test, type Page } from "@playwright/test";

import { expectNoAxeViolations } from "../e2e-shared/goals-live-flow";
import { useDemoSession } from "../e2e-shared/live-session";
import { realtimePath, realtimeTop, waitForRealtimeScreen, waitForRealtimeWindow } from "../e2e-shared/realtime-live-flow";
import { acceptedEvents, demoPage, demoStand, ingestResults, newVisitor, overviewPath } from "../e2e-shared/report-live-flow";

/**
 * 4-13 S8 live «Недавняя активность» on the local staging stand. A visitor of
 * this run views a page of its own a few times, coming from a referrer of its
 * own; once the realtime window ends after the last acknowledgement, the
 * per-minute series, the top pages and the top sources show those views. The
 * screen's minute refresh keeps the focus and the environment (in real time:
 * the refresh is the screen's own minute, not a mocked clock).
 */

const VIEWS = 3;
/** The demo site's own pageview and the run's views of its page. */
const EVENTS = 1 + VIEWS;
const MINUTE_MS = 60_000;
/** One refresh of the screen (realtime-query.ts, every minute) and the answer's way back. */
const REFRESH_TIMEOUT_MS = 90_000;
/** The watermark, the window's next minute, the screens and one real refresh: above the config's 180 s. */
const JOURNEY_TIMEOUT_MS = 360_000;

/**
 * The run's page segment: lower-case letters g–z only, so ingestion's path cleaning keeps it (privacy.md
 * «Сегменты-идентификаторы» turns a UUID, hex or a long letters-and-digits segment into `:redacted` or `:id`).
 */
const runToken = (): string => [...randomBytes(12)].map((byte) => String.fromCharCode(103 + (byte % 20))).join("");
const minuteLabel = (at: number): string => new Date(at).toISOString().slice(11, 16);
const minuteStart = (at: number): number => at - (at % MINUTE_MS);

test.describe.configure({ mode: "serial", timeout: JOURNEY_TIMEOUT_MS });

test.beforeEach(async ({ page }) => {
  await useDemoSession(page);
});

/** The run's views: the referrer host and the page are the run's own, so the top lists can name them. */
async function sendViews(page: Page, run: string): Promise<{ readonly path: string; readonly source: string; readonly sentFrom: number; readonly acceptedBy: Date }> {
  const stand = demoStand();
  const source = `realtime-${run}.example`;
  const collected = ingestResults(page, stand);
  const sentFrom = Date.now();
  await page.goto(demoPage(stand, "/"), { referer: `http://${source}/` });
  await page.waitForFunction(() => "metrilark" in window);
  // A query change is a navigation for the SDK; the report's path is canonical, without the query.
  const path = await page.evaluate(async ([prefix, views]) => {
    for (let view = 1; view <= views; view += 1) history.pushState(null, "", `${prefix}?view=${view}`);
    await (window as unknown as { metrilark: { flush: () => Promise<void> } }).metrilark.flush();
    return location.pathname;
  }, [`/realtime-live/${run}`, VIEWS] as const);
  return { path, source, sentFrom, acceptedBy: await acceptedEvents(collected, EVENTS) };
}

/** The pageviews of the minute table's rows from `from` to `to`, both minutes included. */
async function minuteTableViews(page: Page, from: number, to: number): Promise<number> {
  await page.getByText("Таблица по минутам", { exact: true }).click();
  const table = page.getByRole("table", { name: "Просмотры по минутам" });
  await expect(table).toBeVisible();
  let views = 0;
  for (let minute = minuteStart(from); minute <= minuteStart(to); minute += MINUTE_MS) {
    const cell = table.getByRole("row").filter({ has: page.getByRole("rowheader", { name: minuteLabel(minute), exact: true }) }).getByRole("cell");
    const text = await cell.textContent();
    expect(text, `the minute ${minuteLabel(minute)} has data`).toMatch(/^\d+$/u);
    views += Number.parseInt(text ?? "0", 10);
  }
  return views;
}

test("live realtime: the run's views are in the per-minute series and the top lists once the window passes them; axe", async ({ browser, page }) => {
  const stand = demoStand();
  const run = runToken();
  const visitor = await newVisitor(browser);
  let sent: Awaited<ReturnType<typeof sendViews>>;
  try {
    sent = await sendViews(await visitor.newPage(), run);
  } finally {
    await visitor.close();
  }
  const answer = await waitForRealtimeWindow(page.request, stand, sent.acceptedBy);
  // The API first: the window holds the views, so the screen has them to show.
  expect(answer.pages.find((item) => item.path === sent.path)?.pageviews, "getRealtimeReport pages").toBe(VIEWS);
  expect(answer.sources.find((item) => item.referrer_source === sent.source)?.pageviews, "getRealtimeReport sources").toBe(EVENTS);

  await page.goto(realtimePath(stand));
  await waitForRealtimeScreen(page);
  await expect(page.getByText(/^Окно \d{2}:\d{2}–\d{2}:\d{2}/u)).toBeVisible();
  await expect(realtimeTop(page, "Страницы").filter({ hasText: sent.path })).toHaveText(new RegExp(`^${sent.path}\\s*${VIEWS}$`, "u"));
  await expect(realtimeTop(page, "Источники").filter({ hasText: sent.source })).toHaveText(new RegExp(`^${sent.source.replaceAll(".", "\\.")}\\s*${EVENTS}$`, "u"));
  // Other journeys share the demo project, so the run's minutes hold at least its own views.
  expect(await minuteTableViews(page, sent.sentFrom, sent.acceptedBy.getTime())).toBeGreaterThanOrEqual(EVENTS);
  await expectNoAxeViolations(page, "the realtime screen with data");
});

test("live realtime: the minute refresh keeps the focus and the chosen environment", async ({ page }) => {
  const stand = demoStand();
  const answers: string[] = [];
  page.on("response", (response) => {
    const url = new URL(response.url());
    if (url.pathname.endsWith(`/projects/${stand.project}/reports/realtime`) && response.status() === 200) answers.push(url.searchParams.get("environment") ?? "");
  });
  // The environment chosen on another screen comes along with the sidebar's link.
  await page.goto(`${overviewPath(stand)}?env=staging`);
  await page.getByRole("navigation", { name: "Разделы" }).getByRole("link", { name: "Недавняя активность", exact: true }).click();
  await expect(page.getByRole("heading", { level: 1, name: "Недавняя активность" })).toBeVisible();
  await expect(page).toHaveURL(/[?&]env=staging(?:&|$)/u);
  const staging = page.getByRole("radio", { name: "Staging", exact: true });
  await expect(staging).toBeChecked();
  await expect.poll(() => answers.length).toBeGreaterThan(0);
  await staging.focus();
  const before = answers.length;
  await expect.poll(() => answers.length, { timeout: REFRESH_TIMEOUT_MS, message: "the screen's own refresh" }).toBeGreaterThan(before);
  expect(answers.every((environment) => environment === "staging"), "every answer is staging's").toBe(true);
  await expect(staging).toBeFocused();
  await expect(staging).toBeChecked();
  await expect(page).toHaveURL(/[?&]env=staging(?:&|$)/u);
  await expectNoAxeViolations(page, "the realtime screen of staging");
});
