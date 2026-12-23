import { expect, type APIRequestContext, type Locator, type Page } from "@playwright/test";
import { z } from "zod";

import type { DemoStand } from "./report-live-flow";

/**
 * The live «Недавняя активность» (4-13 S8): the realtime answer of the demo
 * project and the wait until its window holds the minute of the last sent
 * event. The window ends at the start of the minute that holds the
 * watermark and that end is excluded (metrics.md «Realtime»), so a sent
 * event is in the window only once `window.to` is past its acknowledgement:
 * the wait is by the API's own `window.to`, not a timer.
 */

/** The watermark's own wait (report-live-flow.ts) plus up to a minute until the window's end passes the event's minute. */
const REALTIME_WINDOW_TIMEOUT_MS = 210_000;

const realtimeSchema = z.object({
  window: z.object({ from: z.string(), to: z.string() }).strict(),
  minutes: z.array(z.object({ minute: z.string(), pageviews: z.number().int().nullable() }).passthrough()),
  pages: z.array(z.object({ path: z.string(), pageviews: z.number().int() }).strict()),
  sources: z.array(z.object({ referrer_source: z.string().nullable(), pageviews: z.number().int() }).strict()),
}).passthrough();

export type LiveRealtime = z.infer<typeof realtimeSchema>;

export const realtimePath = (stand: DemoStand): string => `/o/${stand.organization}/p/${stand.project}/realtime`;

/** getRealtimeReport of the demo project's production environment. */
export async function realtimeReport(request: APIRequestContext, stand: DemoStand): Promise<LiveRealtime> {
  const response = await request.get(`/api/v1/orgs/${stand.organization}/projects/${stand.project}/reports/realtime?environment=production`);
  // A thrown probe is retried by expect.poll; the last error is in its timeout report.
  if (response.status() !== 200) throw new Error(`getRealtimeReport HTTP ${response.status()}`);
  return realtimeSchema.parse(await response.json());
}

/** Waits until the realtime window ends after `acceptedBy`, so every event acknowledged before it is in one of its minutes. */
export async function waitForRealtimeWindow(request: APIRequestContext, stand: DemoStand, acceptedBy: Date): Promise<LiveRealtime> {
  let latest: LiveRealtime | null = null;
  await expect.poll(async () => {
    latest = await realtimeReport(request, stand);
    return Date.parse(latest.window.to);
  }, { timeout: REALTIME_WINDOW_TIMEOUT_MS, intervals: [2_000, 5_000], message: `realtime window.to passes ${acceptedBy.toISOString()}` }).toBeGreaterThan(acceptedBy.getTime());
  if (latest === null) throw new Error("getRealtimeReport was never read");
  return latest;
}

/** The rows of one top list of the screen («Страницы» or «Источники»). */
export function realtimeTop(page: Page, title: "Страницы" | "Источники"): Locator {
  return page.getByRole("main").locator("section").filter({ has: page.getByRole("heading", { level: 3, name: title, exact: true }) }).getByRole("listitem");
}

/** Waits for the screen's first answer: the «Обновлено» line is there only with data. */
export async function waitForRealtimeScreen(page: Page): Promise<void> {
  await expect(page.getByRole("heading", { level: 1, name: "Недавняя активность" })).toBeVisible();
  await expect(page.getByRole("status").filter({ hasText: /^Обновлено \d{2}:\d{2}$/u })).toBeVisible();
}
