import AxeBuilder from "@axe-core/playwright";
import { expect, type BrowserContext, type Page } from "@playwright/test";

/**
 * Levers of the mock build's report routes (`src/mocks/reports.ts`) for e2e:
 * the error case answered by every report, registry hold of an entity, and the
 * per-operation request counter the mock keeps in `sessionStorage`.
 */

export const ORG = "org_01j3tw4000e00800000000005h";
export const PROJECT = "prj_01j3tw4000e008000000000051";
/** `projects.json`: the name must not be on a hold or deletion screen. */
export const PROJECT_NAME = "Блог Metrilark";
export const BASE = `/o/${ORG}/p/${PROJECT}`;

const REQUESTS_KEY = "mlk_report_requests";
const REQUEST_LOG_KEY = "mlk_e2e_report_request_log";
const WCAG_AA = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];

export type ReportOperationName = "getOverviewReport" | "getTimeseriesReport" | "getBreakdownReport" | "getRangeEstimate" | "listDimensions" | "getPortfolioReport" | "getDiagnostics" | "getRealtimeReport";

/** Every report answers this case of `errors.json` (or a local one) until the cookie is cleared. */
export async function answerReportsWith(context: BrowserContext, baseURL: string | undefined, caseId: string): Promise<void> {
  await context.addCookies([{ name: "mlk_report_error", value: caseId, url: requireBaseUrl(baseURL) }]);
}

export async function clearReportError(context: BrowserContext): Promise<void> {
  await context.clearCookies({ name: "mlk_report_error" });
}

/** `listProjects` and the session show this project or organization under registry hold. */
export async function holdEntity(context: BrowserContext, baseURL: string | undefined, entityId: string): Promise<void> {
  await context.addCookies([{ name: "mlk_registry_hold", value: entityId, url: requireBaseUrl(baseURL) }]);
}

/** How many requests of the operation reached the mock in this tab. */
export async function reportRequests(page: Page, operation: ReportOperationName): Promise<number> {
  const counts = await page.evaluate((key) => JSON.parse(sessionStorage.getItem(key) ?? "{}") as Record<string, number>, REQUESTS_KEY);
  return counts[operation] ?? 0;
}

/** The dates of every report request the mock saw, oldest first (`from`/`to` as sent). */
export async function reportRequestRanges(page: Page): Promise<{ operation: string; from: string | null; to: string | null }[]> {
  return page.evaluate(() => JSON.parse(sessionStorage.getItem("mlk_report_request_ranges") ?? "[]") as { operation: string; from: string | null; to: string | null }[]);
}

/**
 * Logs the page clock's time of every report request the mock counts, so a test
 * asserts «not earlier than Retry-After» on the mock's own timeline. Call before
 * the first navigation; with `page.clock` the times are the fake clock's.
 */
export async function recordReportRequestTimes(page: Page): Promise<void> {
  await page.addInitScript(({ requestsKey, logKey }) => {
    // The original from the descriptor, to call it with each storage as `this`.
    const setItem = Object.getOwnPropertyDescriptor(Storage.prototype, "setItem")?.value as (this: Storage, key: string, value: string) => void;
    Storage.prototype.setItem = function record(this: Storage, key: string, value: string) {
      if (key === requestsKey) {
        const before = JSON.parse(this.getItem(key) ?? "{}") as Record<string, number>;
        const after = JSON.parse(value) as Record<string, number>;
        const log = JSON.parse(this.getItem(logKey) ?? "[]") as { operation: string; at: number }[];
        const added = Object.keys(after).filter((operation) => after[operation] !== before[operation]).map((operation) => ({ operation, at: Date.now() }));
        setItem.call(this, logKey, JSON.stringify([...log, ...added]));
      }
      setItem.call(this, key, value);
    };
  }, { requestsKey: REQUESTS_KEY, logKey: REQUEST_LOG_KEY });
}

/** Page-clock times of the operation's requests, oldest first (needs `recordReportRequestTimes`). */
export async function reportRequestTimes(page: Page, operation: ReportOperationName): Promise<number[]> {
  const log = await page.evaluate((key) => JSON.parse(sessionStorage.getItem(key) ?? "[]") as { operation: string; at: number }[], REQUEST_LOG_KEY);
  return log.filter((entry) => entry.operation === operation).map((entry) => entry.at);
}

/** Gaps between consecutive times. */
export const gapsBetween = (times: readonly number[]): number[] => times.slice(1).map((time, index) => time - (times[index] ?? time));

/** The network conditions under which Chromium reports itself online and does not throttle. */
const ONLINE_CONDITIONS = { offline: false, latency: 0, downloadThroughput: 0, uploadThroughput: 0 };

/**
 * Online or offline as the page sees it: `navigator.onLine` and its events,
 * which react-query's `onlineManager` follows. The CI image runs without a
 * network (`--network none`), where Chromium starts offline and
 * `context.setOffline(false)` only returns to that, with no `online` event; the
 * online side is therefore pinned over CDP, so both sides are real transitions
 * on any machine. The session stays attached: detaching would drop the pin.
 */
export async function setNetwork(context: BrowserContext, page: Page, isOnline: boolean): Promise<void> {
  await context.setOffline(!isOnline);
  if (isOnline) {
    const session = await context.newCDPSession(page);
    await session.send("Network.emulateNetworkConditions", ONLINE_CONDITIONS);
  }
  await expect.poll(() => page.evaluate(() => navigator.onLine)).toBe(isOnline);
}

/** No axe violation of any impact (D12). */
export async function expectNoAxeViolations(page: Page): Promise<void> {
  const results = await new AxeBuilder({ page }).withTags(WCAG_AA).analyze();
  expect(results.violations.map((violation) => `${violation.id} (${violation.impact ?? "?"}): ${violation.nodes.map((node) => node.target.join(" ")).join(", ")}`)).toEqual([]);
}

function requireBaseUrl(baseURL: string | undefined): string {
  if (baseURL === undefined) throw new Error("playwright.config.ts must set use.baseURL for the mock cookies");
  return baseURL;
}
