import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { expect, type APIRequestContext, type Browser, type BrowserContext, type Page, type Response } from "@playwright/test";
import { z } from "zod";

/**
 * The shared steps of the live report journeys on the local staging stand
 * (4-14, `scripts/dev/staging-up.sh`): the demo account from stack.env, the
 * demo site whose browser SDK sends events through Caddy to ingest, and the
 * wait for the report watermark. 4-02, 4-03 and 4-13 add their screens on top.
 *
 * Every journey browses the demo site from its own browser context with its
 * own user agent: the visitor is a hash of IP and user agent (ADR-0005) and a
 * change of source never starts a new visit (metrics.md «Визит»), so a shared
 * visitor would carry the first journey's UTM into every later one.
 */

/** The demo project of stand_bootstrap.py; its timezone is Etc/UTC. */
export type DemoStand = {
  readonly demoUrl: string;
  readonly ingestUrl: string;
  readonly email: string;
  readonly password: string;
  readonly organization: string;
  readonly project: string;
};

const INGEST_TIMEOUT_MS = 60_000;
/** The watermark trails the journal horizon by ~31 s (ADR-0002 п. 4) plus the worker's flush (4-14 risk R-4). */
const WATERMARK_TIMEOUT_MS = 150_000;
const INGEST_PATH = "/v1/events";

const ingestResultSchema = z.object({ results: z.array(z.object({ status: z.string(), code: z.string().optional() }).passthrough()).min(1) }).passthrough();
const freshnessSchema = z.object({ freshness: z.object({ processed_until: z.string() }).passthrough() }).passthrough();
const breakdownSchema = z.object({
  data: z.object({
    breakdown: z.object({
      rows: z.array(z.object({ value: z.string().nullable(), metrics: z.array(z.object({ key: z.string(), value: z.number().nullable() }).passthrough()) }).passthrough()),
    }).passthrough(),
  }).passthrough(),
}).passthrough();
const DAY_MS = 86_400_000;
/** Enough for every value a journey sends: the 7-day reports read up to this many rows. */
const BREAKDOWN_LIMIT = "100";

export type IngestResult = z.infer<typeof ingestResultSchema>["results"][number];
export type BreakdownRow = z.infer<typeof breakdownSchema>["data"]["breakdown"]["rows"][number];

function standValue(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is missing: run on the local staging stand (scripts/dev/staging-up.sh up)`);
  return value;
}

export function demoStand(): DemoStand {
  return {
    demoUrl: standValue("METRILARK_LIVE_DEMO_URL"),
    ingestUrl: standValue("METRILARK_LIVE_INGEST_URL"),
    email: standValue("METRILARK_LIVE_DEMO_EMAIL"),
    password: readFileSync(standValue("METRILARK_LIVE_DEMO_PASSWORD_FILE"), "utf8"),
    organization: standValue("METRILARK_LIVE_DEMO_ORG_ID"),
    project: standValue("METRILARK_LIVE_DEMO_PROJECT_ID"),
  };
}

/**
 * A page of the demo site. METRILARK_LIVE_DEMO_URL ends with "/": joining by
 * hand gives "//path", which no route matches, so the URL is resolved instead.
 */
export const demoPage = (stand: DemoStand, path: string): string => new URL(path, stand.demoUrl).href;

export const utcDate = (at: Date): string => at.toISOString().slice(0, 10);

/** A desktop Chrome user agent of its own: a new visitor that the parser still reads as Chrome on Windows. */
export function visitorAgent(): string {
  const build = Number.parseInt(randomUUID().replaceAll("-", "").slice(0, 6), 16) % 60_000;
  return `Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.${build}.0 Safari/537.36`;
}

/** A fresh visitor's context for the demo site. The caller closes it. */
export function newVisitor(browser: Browser): Promise<BrowserContext> {
  return browser.newContext({ userAgent: visitorAgent(), ignoreHTTPSErrors: true });
}

/**
 * Collects the per-event results of the SDK's requests on a demo page. A
 * refusal of the whole request (503 with Retry-After of a just-published
 * quota window) is retried by the SDK itself, so only 202 bodies count.
 */
export function ingestResults(page: Page, stand: DemoStand): { readonly results: IngestResult[]; readonly refusals: number[] } {
  const results: IngestResult[] = [];
  const refusals: number[] = [];
  page.on("response", (response: Response) => {
    if (!response.url().startsWith(`${stand.ingestUrl}${INGEST_PATH}`) || response.request().method() !== "POST") return;
    if (response.status() !== 202) {
      refusals.push(response.status());
      return;
    }
    void response.json().then((body: unknown) => { results.push(...ingestResultSchema.parse(body).results); }, () => undefined);
  });
  return { results, refusals };
}

/** Waits until `count` events of this page were accepted; returns the moment after the last acknowledgement. */
export async function acceptedEvents(collected: ReturnType<typeof ingestResults>, count: number): Promise<Date> {
  await expect.poll(() => collected.results.filter((result) => result.status === "accepted").length, {
    timeout: INGEST_TIMEOUT_MS, message: `accepted events (refused requests: ${collected.refusals.join(",") || "none"})`,
  }).toBe(count);
  expect(collected.results.filter((result) => result.status !== "accepted")).toEqual([]);
  return new Date();
}

/**
 * Logs the demo owner in through the login form. Only the live global setup
 * does: journeys share its session (`useDemoSession`, login budget in
 * `live-session.ts`).
 */
export async function loginDemo(page: Page, stand: DemoStand): Promise<void> {
  await page.goto("/login");
  await page.getByLabel("Email", { exact: true }).fill(stand.email);
  await page.getByLabel("Пароль", { exact: true }).fill(stand.password);
  await page.getByRole("button", { name: "Войти", exact: true }).click();
  await expect(page).not.toHaveURL(/\/login(?:\?|$)/);
}

export const overviewPath = (stand: DemoStand): string => `/o/${stand.organization}/p/${stand.project}/overview`;
export const reportPath = (stand: DemoStand, dimension: string): string => `/o/${stand.organization}/p/${stand.project}/reports/${encodeURIComponent(dimension)}`;

/** From the organization's projects to the demo project's overview, as a user picks a project. */
export async function openDemoOverview(page: Page, stand: DemoStand): Promise<void> {
  await page.goto(`/o/${stand.organization}/projects`);
  await page.locator(`a[href^="${overviewPath(stand)}"]`).click();
  await expect(page).toHaveURL(new RegExp(`${overviewPath(stand)}(?:\\?|$)`));
  await waitForReportScreen(page, "Обзор проекта");
}

export async function waitForReportScreen(page: Page, heading: string): Promise<void> {
  await expect(page.getByRole("heading", { level: 1, name: heading })).toBeVisible();
  await expect(page.getByRole("status", { name: /^Загрузка/ })).toHaveCount(0);
}

async function processedUntil(request: APIRequestContext, stand: DemoStand): Promise<number> {
  const today = utcDate(new Date());
  const query = new URLSearchParams({ environment: "production", from: today, to: today });
  const response = await request.get(`/api/v1/orgs/${stand.organization}/projects/${stand.project}/reports/overview?${query.toString()}`);
  // A thrown probe is retried by expect.poll; the last error is in its timeout report.
  if (response.status() !== 200) throw new Error(`getOverviewReport HTTP ${response.status()}`);
  return Date.parse(freshnessSchema.parse(await response.json()).freshness.processed_until);
}

/**
 * Waits by the API's own answer, not a timer: every event accepted before
 * `processed_until` is counted (OpenAPI `ReportEnvelope.freshness`), so once
 * the watermark passes `acceptedBy` the reports hold every sent event.
 */
export async function waitForWatermark(request: APIRequestContext, stand: DemoStand, acceptedBy: Date): Promise<void> {
  await expect.poll(() => processedUntil(request, stand), {
    timeout: WATERMARK_TIMEOUT_MS, intervals: [2_000, 5_000], message: `processed_until passes ${acceptedBy.toISOString()}`,
  }).toBeGreaterThanOrEqual(acceptedBy.getTime());
}

/** getBreakdownReport of the last 7 days (the «7 дней» preset in the project's Etc/UTC), in the API's order. */
export async function breakdownRows(request: APIRequestContext, stand: DemoStand, dimension: string): Promise<BreakdownRow[]> {
  const query = new URLSearchParams({ environment: "production", from: utcDate(new Date(Date.now() - 6 * DAY_MS)), to: utcDate(new Date()), limit: BREAKDOWN_LIMIT });
  const response = await request.get(`/api/v1/orgs/${stand.organization}/projects/${stand.project}/reports/breakdown/${dimension}?${query.toString()}`);
  expect(response.status(), `getBreakdownReport ${dimension}: ${await response.text()}`).toBe(200);
  return breakdownSchema.parse(await response.json()).data.breakdown.rows;
}

export const visitorsOf = (row: BreakdownRow | undefined): number => row?.metrics.find((metric) => metric.key === "visitors")?.value ?? 0;
