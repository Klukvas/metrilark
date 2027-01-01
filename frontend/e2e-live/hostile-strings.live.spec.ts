import { expect, test, type Page } from "@playwright/test";
import { z } from "zod";

import { createLiveFunnel, createLiveGoal, journeyRun, removeRunItems, type JourneyRun } from "../e2e-shared/goals-live-flow";
import { hostilePropertyDimensions } from "../e2e-shared/hostile-dimensions";
import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS, type HostileString } from "../e2e-shared/hostile-strings";
import { asDemoOwner, useDemoSession } from "../e2e-shared/live-session";
import { createLiveProject, withLiveProject } from "../e2e-shared/project-live";
import {
  acceptedEvents, breakdownRows, demoPage, demoStand, ingestResults, newVisitor, overviewPath, reportPath, waitForReportScreen, waitForWatermark, type DemoStand,
} from "../e2e-shared/report-live-flow";
import { realtimePath, realtimeTop, waitForRealtimeScreen, waitForRealtimeWindow } from "../e2e-shared/realtime-live-flow";
import { holdPropertyKey, releasePropertyKey, runRegistryPass } from "./registry-lever";

/**
 * 4-01 live hostile strings (stage-4-screens.md, S-7) on the local staging
 * stand. Each shared hostile string travels from the demo site's SDK as UTM
 * values, a path and a string property, with a referrer of its own; the
 * overview and the detailed reports show them literally, create no element or
 * `on*` attribute from them and raise no `securitypolicyviolation`. An event
 * name and a property key with a hostile name are refused at ingest and never
 * reach a report. The connection screen (4-03 S8) of the demo project and of
 * a project named with hostile strings shows them as text too.
 * 4-02 S12 adds the events screen (the refused name and key on neither list;
 * the property's values opened from it after the stand's registry pass, 4-13 B1;
 * a held key leaves the registry list, 4-13 B2 and C1), goals and funnels named with the
 * strings (goals screen, funnels list, report and editor, the overview's
 * goals card and picker) and the portfolio row of a hostile project.
 * 4-13 S8 adds «Недавняя активность»: the hostile paths among its top pages
 * and the referrers' hosts among its top sources, as text.
 * Extensible: 4-03 and 4-13 add their screens to `REPORT_SCREENS` or their
 * own tests on the same events.
 */

const PATH_PREFIX = "/hostile-strings";
const EVENT_NAME = "hostile_strings";
const PROPERTY_KEY = "label";
/** Events per visitor: the landing pageview, the pageview of the hostile path and one custom event. */
const EVENTS_PER_VISITOR = 3;
const REPORT_SCREENS = [
  { dimension: "utm_campaign", heading: "UTM-кампания" },
  { dimension: "utm_source", heading: "UTM-источник" },
  { dimension: "utm_medium", heading: "UTM-канал" },
] as const;

/** Sending one visitor per string, waiting for the watermark and the screens: above the config's 180 s. */
const JOURNEY_TIMEOUT_MS = 360_000;

const integrationPath = (organization: string, project: string): string => `/o/${organization}/p/${project}/integration`;
const projectPath = (stand: DemoStand): string => `/o/${stand.organization}/p/${stand.project}`;
/** A list's texts that carry any hostile string as it would be shown. */
const hostileTexts = (texts: readonly string[]): readonly string[] => texts.filter((text) => HOSTILE_STRINGS.some((hostile) => text.includes(hostile.visible)));

const demoConfigSchema = z.object({ project: z.string(), endpoint: z.string() });
const propertyKeysSchema = z.object({
  items: z.array(z.object({ key: z.string() }).passthrough()),
  property_key_hold: z.object({ held_at: z.string() }).strict().nullable(),
}).passthrough();
const refusalSchema = z.object({ results: z.array(z.object({ status: z.string(), code: z.string().optional() }).passthrough()) }).passthrough();

type SentPath = { readonly hostile: HostileString; readonly path: string };

/** Plain http like the demo site: the browser drops an https referrer on the downgrade to an http page. */
const referrerOf = (index: number, hostile: HostileString): string => `http://hostile-${index}.example/${encodeURIComponent(hostile.value)}?q=${encodeURIComponent(hostile.value)}`;

/** One visitor per string: a visit keeps the UTM of its first pageview (metrics.md «Визит»). */
async function sendAsVisitor(page: Page, stand: DemoStand, index: number, hostile: HostileString): Promise<{ readonly path: string; readonly acceptedBy: Date }> {
  const collected = ingestResults(page, stand);
  const utm = new URLSearchParams({ utm_source: hostile.value, utm_medium: hostile.value, utm_campaign: hostile.value });
  await page.goto(demoPage(stand, `/?${utm.toString()}`), { referer: referrerOf(index, hostile) });
  await page.waitForFunction(() => "metrilark" in window);
  // The SDK records a pageview on pushState; the browser percent-encodes the path as a link would.
  const path = await page.evaluate(([prefix, value]) => {
    history.pushState(null, "", `${prefix}/${value}`);
    return location.pathname;
  }, [PATH_PREFIX, hostile.value] as const);
  await page.evaluate(([name, key, value]) => {
    const tracker = (window as unknown as { metrilark: { track: (event: string, properties: Record<string, string>) => unknown; flush: () => Promise<void> } }).metrilark;
    tracker.track(name, { [key]: value });
    return tracker.flush();
  }, [EVENT_NAME, PROPERTY_KEY, hostile.value] as const);
  return { path, acceptedBy: await acceptedEvents(collected, EVENTS_PER_VISITOR) };
}

/** A hostile event name and a hostile property key, sent past the SDK's own checks: ingest refuses both. */
async function sendRefused(page: Page): Promise<z.infer<typeof refusalSchema>["results"]> {
  const hostile = HOSTILE_STRINGS[0]?.value ?? "<img src=x onerror=alert(1)>";
  const answer = await page.evaluate(async ([name, value, eventName]) => {
    const config = (window as unknown as { metrilarkDemo?: unknown }).metrilarkDemo;
    const event = (eventName: string, properties?: Record<string, string>) => ({
      schema_version: 1, event_id: crypto.randomUUID(), name: eventName, occurred_at: new Date().toISOString(), url: location.href, ...(properties ? { properties } : {}),
    });
    const { project, endpoint } = config as { project: string; endpoint: string };
    const response = await fetch(`${endpoint}?pid=${encodeURIComponent(project)}&sdk=browser/0.2.1`, {
      method: "POST", mode: "cors", credentials: "omit", headers: { "Content-Type": "text/plain;charset=UTF-8" },
      body: JSON.stringify({ events: [event(name), event(eventName, { [value]: "x" })] }),
    });
    return { status: response.status, body: await response.json() as unknown };
  }, [hostile, hostile, EVENT_NAME] as const);
  expect(answer.status).toBe(202);
  return refusalSchema.parse(answer.body).results;
}

/** Nothing from the data became markup, an event handler or a link to a script. */
async function expectNothingCreated(page: Page): Promise<void> {
  const main = page.getByRole("main");
  await expect(main.locator(HOSTILE_MARKUP_SELECTOR)).toHaveCount(0);
  expect(await page.evaluate(() => [...document.querySelectorAll("*")].flatMap((element) => [...element.attributes].map((attribute) => attribute.name)).filter((name) => name.startsWith("on")))).toEqual([]);
  expect(await page.evaluate(() => [...document.querySelectorAll("a[href]")].map((link) => link.getAttribute("href") ?? "").filter((href) => /^\s*javascript:/i.test(href)))).toEqual([]);
}

/** Every `securitypolicyviolation` and dialog of the test's page, across its navigations. */
async function watchPage(page: Page): Promise<{ readonly violations: string[]; readonly dialogs: string[] }> {
  const violations: string[] = [];
  const dialogs: string[] = [];
  await page.exposeFunction("reportCspViolation", (violation: string) => { violations.push(violation); });
  await page.addInitScript(() => {
    const report = (window as unknown as { reportCspViolation: (violation: string) => void }).reportCspViolation;
    document.addEventListener("securitypolicyviolation", (event) => { report(`${event.violatedDirective} ${event.blockedURI}`); });
  });
  page.on("dialog", (dialog) => { dialogs.push(dialog.message()); void dialog.dismiss(); });
  return { violations, dialogs };
}

let sent: readonly SentPath[] = [];
let sentBy = new Date(0);
let watched: Awaited<ReturnType<typeof watchPage>> = { violations: [], dialogs: [] };

test.describe.configure({ mode: "serial", timeout: JOURNEY_TIMEOUT_MS });

test.beforeAll(async ({ browser }) => {
  const stand = demoStand();
  const paths: SentPath[] = [];
  let acceptedBy = new Date(0);
  for (const [index, hostile] of HOSTILE_STRINGS.entries()) {
    const visitor = await newVisitor(browser);
    try {
      const result = await sendAsVisitor(await visitor.newPage(), stand, index, hostile);
      paths.push({ hostile, path: result.path });
      acceptedBy = result.acceptedBy;
    } finally {
      await visitor.close();
    }
  }
  const refusingVisitor = await newVisitor(browser);
  try {
    const demo = await refusingVisitor.newPage();
    await demo.goto(demoPage(stand, "/"));
    const config = demoConfigSchema.safeParse(await demo.evaluate(() => (window as unknown as { metrilarkDemo?: unknown }).metrilarkDemo));
    expect(config.success, "the demo site is configured").toBe(true);
    expect((await sendRefused(demo)).map((result) => result.status)).toEqual(["rejected", "rejected"]);
  } finally {
    await refusingVisitor.close();
  }
  await asDemoOwner(browser, ({ request }) => waitForWatermark(request, stand, acceptedBy));
  sent = paths;
  sentBy = acceptedBy;
});

test.beforeEach(async ({ page }) => {
  watched = await watchPage(page);
  await useDemoSession(page);
});

test.afterEach(() => {
  expect(watched.violations, "securitypolicyviolation").toEqual([]);
  expect(watched.dialogs, "dialogs").toEqual([]);
});

test("live hostile strings: shown literally on the overview and detailed reports, hostile names refused", async ({ page }) => {
  const stand = demoStand();
  await page.goto(`${overviewPath(stand)}?period=7d`);
  await waitForReportScreen(page, "Обзор проекта");
  const sources = page.getByRole("region", { name: "Источники", exact: true });
  await sources.getByRole("tab", { name: "Кампании" }).click();
  for (const { hostile } of sent) await expect(sources.getByRole("table").getByRole("rowheader").filter({ hasText: hostile.visible })).toHaveCount(1);
  await expectNothingCreated(page);

  for (const screen of REPORT_SCREENS) {
    await page.goto(`${reportPath(stand, screen.dimension)}?period=7d`);
    await waitForReportScreen(page, screen.heading);
    const headers = page.getByRole("table").getByRole("rowheader");
    for (const { hostile } of sent) await expect(headers.filter({ hasText: hostile.visible }), `${screen.dimension}: ${hostile.name}`).toHaveCount(1);
    await expectNothingCreated(page);
  }

  // The property values byte for byte from getBreakdownReport: on screen they need the key in the registry
  // (the events screen test).
  const values = (await breakdownRows(page.request, stand, `prop:${PROPERTY_KEY}`)).map((row) => row.value);
  for (const { hostile } of sent) expect(values, `prop:${PROPERTY_KEY}: ${hostile.name}`).toContain(hostile.value);

  await page.goto(`${reportPath(stand, "path")}?period=7d`);
  await waitForReportScreen(page, "Страница");
  for (const { hostile, path } of sent) await expect(page.getByRole("table").getByRole("rowheader", { name: path, exact: true }), hostile.name).toHaveCount(1);
  await expectNothingCreated(page);

  await page.goto(`${reportPath(stand, "referrer_source")}?period=7d`);
  await waitForReportScreen(page, "Источник");
  for (const index of sent.keys()) await expect(page.getByRole("table").getByRole("rowheader", { name: `hostile-${index}.example`, exact: true })).toHaveCount(1);
  await expectNothingCreated(page);

  // The refused name and key reach no report: only the valid event name, and no dimension of the hostile key.
  await page.goto(`${reportPath(stand, "name")}?period=7d`);
  await waitForReportScreen(page, "Событие");
  // allTextContents does not wait: the table is read once the valid name is on screen.
  await expect(page.getByRole("table").getByRole("rowheader", { name: EVENT_NAME, exact: true })).toBeVisible();
  const names = await page.getByRole("table").getByRole("rowheader").allTextContents();
  expect(names.filter((name) => name.includes("<") || name.includes(">"))).toEqual([]);
  await expectNothingCreated(page);
  const dimensions = await page.request.get(`/api/v1/orgs/${stand.organization}/projects/${stand.project}/dimensions?environment=production`);
  expect(dimensions.status()).toBe(200);
  expect(hostilePropertyDimensions(await dimensions.json())).toEqual([]);
});

test("live hostile strings: shown literally on the realtime screen's top pages and sources", async ({ page }) => {
  const stand = demoStand();
  // The realtime window ends at the watermark's minute: it holds the strings once it ends after their acknowledgement.
  const answer = await waitForRealtimeWindow(page.request, stand, sentBy);
  const answered = answer.pages.map((item) => item.path);
  for (const { hostile, path } of sent) expect(answered, `getRealtimeReport pages: ${hostile.name}`).toContain(path);
  await page.goto(realtimePath(stand));
  await waitForRealtimeScreen(page);
  const pages = realtimeTop(page, "Страницы");
  for (const { hostile, path } of sent) await expect(pages.filter({ hasText: path }), `realtime pages: ${hostile.name}`).toHaveCount(1);
  const sources = realtimeTop(page, "Источники");
  for (const index of sent.keys()) await expect(sources.filter({ hasText: `hostile-${index}.example` })).toHaveCount(1);
  await expectNothingCreated(page);
});

test("live hostile strings: the events screen lists neither the refused name nor the key; the property's values open from it after the registry pass; a held key leaves the registry", async ({ page }) => {
  const stand = demoStand();
  // The worker learns keys on its first pass of each UTC hour (registry_jobs/schedule.rs), and a fresh stand's
  // first pass ran before these events: the stand's registry pass runs now instead (4-13 B1).
  await runRegistryPass();
  await page.goto(`${projectPath(stand)}/events?period=7d`);
  await waitForReportScreen(page, "События");
  const events = page.getByRole("region", { name: "Имена событий" });
  // allTextContents does not wait: the table is read once the valid name is on screen. The row header also
  // says «нет в реестре» for a name the registry has not learned, so the name is its button's.
  await expect(events.getByRole("rowheader").getByRole("button", { name: EVENT_NAME, exact: true })).toBeVisible();
  expect(hostileTexts(await events.getByRole("rowheader").allTextContents()), "event names").toEqual([]);

  const properties = page.getByRole("region", { name: "Свойства событий" });
  // The detailed report opens only the dimensions the registry lists (getDimensions): with the key there, the link is.
  const valuesLink = properties.getByRole("link", { name: `Значения свойства ${PROPERTY_KEY}`, exact: true });
  await expect(valuesLink).toHaveAttribute("href", `${reportPath(stand, `prop:${PROPERTY_KEY}`)}?period=7d`);
  expect(hostileTexts(await properties.getByRole("listitem").allTextContents()), "property keys").toEqual([]);
  await expectNothingCreated(page);

  await valuesLink.click();
  await waitForReportScreen(page, `Свойство ${PROPERTY_KEY}`);
  const headers = page.getByRole("table").getByRole("rowheader");
  for (const { hostile } of sent) await expect(headers.filter({ hasText: hostile.visible }), `prop:${PROPERTY_KEY}: ${hostile.name}`).toHaveCount(1);
  await expectNothingCreated(page);

  // A held key (4-13 B2) leaves listPropertyKeys, which then says only that a key is held (C1), and comes back on release.
  const registry = async (): Promise<z.infer<typeof propertyKeysSchema>> => {
    const answer = await page.request.get(`/api/v1/orgs/${stand.organization}/projects/${stand.project}/properties?environment=production`);
    expect(answer.status()).toBe(200);
    return propertyKeysSchema.parse(await answer.json());
  };
  const keysOf = (list: z.infer<typeof propertyKeysSchema>): readonly string[] => list.items.map((item) => item.key);
  const before = await registry();
  expect(keysOf(before)).toContain(PROPERTY_KEY);
  expect(before.property_key_hold).toBeNull();
  await holdPropertyKey(stand.project, PROPERTY_KEY);
  try {
    const held = await registry();
    expect(keysOf(held)).not.toContain(PROPERTY_KEY);
    expect(held.property_key_hold).not.toBeNull();
  } finally {
    await releasePropertyKey(stand.project, PROPERTY_KEY);
  }
  const released = await registry();
  expect(keysOf(released)).toContain(PROPERTY_KEY);
  expect(released.property_key_hold).toBeNull();
});

test("live hostile strings: goals and funnels named with them on the goals screen, the funnels, the editor and the overview", async ({ page }) => {
  const stand = demoStand();
  const run: JourneyRun = journeyRun();
  const nameOf = (hostile: HostileString): string => `${hostile.value} ${run.id}`;
  try {
    const funnels: { readonly hostile: HostileString; readonly id: string }[] = [];
    // A project keeps one goal per condition (409 already_exists): each goal is the page of its own string.
    for (const { hostile, path } of sent) {
      await createLiveGoal(page.request, stand, { name: nameOf(hostile), match: { type: "pageview", path } });
      const funnel = await createLiveFunnel(page.request, stand, {
        name: nameOf(hostile), steps: [{ type: "pageview", path: "/" }, { type: "pageview", path }],
      });
      funnels.push({ hostile, id: funnel.id });
    }

    await page.goto(`${projectPath(stand)}/goals?period=7d`);
    await waitForReportScreen(page, "Цели");
    const goalList = page.getByRole("region", { name: "Цели проекта" }).getByRole("listitem");
    const goalReport = page.getByRole("region", { name: "Отчёт по целям" }).getByRole("table", { name: "Браузерные цели" }).getByRole("rowheader");
    for (const hostile of HOSTILE_STRINGS) {
      await expect(goalList.filter({ hasText: `${hostile.visible} ${run.id}` }), `goal list: ${hostile.name}`).toHaveCount(1);
      await expect(goalReport.filter({ hasText: `${hostile.visible} ${run.id}` }), `goals report: ${hostile.name}`).toHaveCount(1);
    }
    await expectNothingCreated(page);

    await page.goto(`${projectPath(stand)}/funnels?period=7d`);
    await waitForReportScreen(page, "Воронки");
    const funnelLinks = page.getByRole("region", { name: "Воронки проекта" }).getByRole("link");
    for (const hostile of HOSTILE_STRINGS) await expect(funnelLinks.filter({ hasText: `${hostile.visible} ${run.id}` }), `funnels: ${hostile.name}`).toHaveCount(1);
    await expectNothingCreated(page);

    for (const { hostile, id } of funnels) {
      await page.goto(`${projectPath(stand)}/funnels/${id}?period=7d`);
      await expect(page.getByRole("heading", { level: 1 }), `funnel report: ${hostile.name}`).toHaveText(`${hostile.visible} ${run.id}`);
      await expectNothingCreated(page);
      await page.getByRole("button", { name: "Изменить", exact: true }).click();
      // A text field holds the name as it is, hidden characters included.
      await expect(page.getByRole("form").getByLabel("Название воронки", { exact: true }), `funnel editor: ${hostile.name}`).toHaveValue(nameOf(hostile));
      await expectNothingCreated(page);
    }

    await page.goto(`${overviewPath(stand)}?period=7d`);
    await waitForReportScreen(page, "Обзор проекта");
    const card = page.getByRole("region", { name: "Цели", exact: true }).getByRole("table", { name: "Цели за период" }).getByRole("rowheader");
    const options = page.getByRole("combobox", { name: "Цель" }).locator("option");
    for (const hostile of HOSTILE_STRINGS) {
      await expect(card.filter({ hasText: `${hostile.visible} ${run.id}` }), `goals card: ${hostile.name}`).toHaveCount(1);
      await expect(options.filter({ hasText: `${hostile.visible} ${run.id}` }), `goal picker: ${hostile.name}`).toHaveCount(1);
    }
    await expectNothingCreated(page);
  } finally {
    await removeRunItems(page.request, stand, run);
  }
});

test("live hostile strings: the connection screen and a project named with them in the portfolio", async ({ page }) => {
  const stand = demoStand();
  // The connection screen of the same project (4-03 S8): its counters and reasons come from these events too.
  await page.goto(integrationPath(stand.organization, stand.project));
  await waitForReportScreen(page, "Подключение и диагностика");
  await expect(page.getByRole("main").getByRole("heading", { name: "За 24 часа", exact: true })).toBeVisible();
  await expectNothingCreated(page);

  // A project named with hostile strings (4-03 S8, 4-02 S12): its screens and the portfolio show the name as text.
  const named = HOSTILE_STRINGS.slice(0, 2);
  const hostileName = named.map((hostile) => hostile.value).join(" ");
  const shownName = named.map((hostile) => hostile.visible).join(" ");
  const project = await createLiveProject(page.request, stand, { name: hostileName });
  await withLiveProject(page.request, stand, project.id, async () => {
    expect(project.name).toBe(hostileName);
    await page.goto(integrationPath(stand.organization, project.id));
    await waitForReportScreen(page, "Подключение и диагностика");
    // The line above the heading; the project picker of the context bar may name it too.
    await expect(page.getByRole("main").locator("p").filter({ hasText: hostileName }).first()).toHaveText(hostileName);
    await expectNothingCreated(page);

    await page.goto(`/o/${stand.organization}/projects`);
    await waitForReportScreen(page, "Проекты");
    await expect(page.getByRole("table").getByRole("rowheader").filter({ hasText: shownName })).toHaveCount(1);
    await expectNothingCreated(page);
  });
});
