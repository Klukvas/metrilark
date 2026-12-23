import { randomUUID } from "node:crypto";
import AxeBuilder from "@axe-core/playwright";
import { expect, type APIRequestContext, type Browser, type Page } from "@playwright/test";
import { z } from "zod";

import { unsafeHeaders } from "./project-live";
import { acceptedEvents, demoPage, ingestResults, newVisitor, waitForWatermark, type DemoStand } from "./report-live-flow";

/**
 * The shared steps of the live goals and funnels journeys (4-02 S11) on the
 * local staging stand: goals and funnels made and removed through the
 * dashboard API as the demo owner of the run's shared session (Origin and CSRF as
 * `project-live.ts` sends them), and the demo site's events a goal and a
 * funnel count — a landing page, a checkout page and a `signup` event — from
 * visitors of different `utm_source`, then the wait for the watermark.
 *
 * Every name, path and event carries the run's id, so the numbers of a run
 * are its own on a demo project the other journeys share, and leftovers of a
 * failed run are found by that id.
 */

const WCAG_AA = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"];

const idSchema = z.object({ id: z.string(), name: z.string() }).passthrough();
const listSchema = z.object({ items: z.array(idSchema) }).passthrough();

export type StepMatch =
  | { readonly type: "pageview"; readonly path: string }
  | { readonly type: "event"; readonly name: string; readonly source_class?: "public_browser" | "trusted_server" };
export type LiveItem = z.infer<typeof idSchema>;

/**
 * One run's paths and event. Eight hex characters stay a plain segment and
 * value: privacy.md masks only 16+ character ids and 32+ character hex.
 */
export interface JourneyRun {
  readonly id: string;
  readonly landing: string;
  readonly checkout: string;
  readonly signup: string;
  /** A `utm_source` of this run. */
  readonly source: (label: string) => string;
}

export function journeyRun(): JourneyRun {
  const id = randomUUID().slice(0, 8);
  return {
    id,
    landing: `/goals-live/${id}/landing`,
    checkout: `/goals-live/${id}/checkout`,
    signup: `signup.${id}`,
    source: (label) => `${label}.${id}`,
  };
}

/** A visitor of the run: where they came from and whether they sign up after the checkout page. */
export interface JourneyVisit {
  readonly source: string;
  readonly signsUp: boolean;
}

const projectApi = (stand: DemoStand): string => `/api/v1/orgs/${stand.organization}/projects/${stand.project}`;

/**
 * One new visitor walks the run: the demo site from `utm_source`, the landing
 * and checkout pages (SDK pageviews on `pushState`), and `signup` if they
 * sign up. Returns the moment the last event was accepted.
 */
async function walk(browser: Browser, stand: DemoStand, run: JourneyRun, visit: JourneyVisit): Promise<Date> {
  const visitor = await newVisitor(browser);
  try {
    const page = await visitor.newPage();
    const collected = ingestResults(page, stand);
    await page.goto(demoPage(stand, `/?${new URLSearchParams({ utm_source: visit.source }).toString()}`));
    await page.waitForFunction(() => "metrilark" in window);
    await page.evaluate(([landing, checkout, signup]) => {
      const tracker = (window as unknown as { metrilark: { track: (event: string) => unknown; flush: () => Promise<void> } }).metrilark;
      history.pushState(null, "", landing);
      history.pushState(null, "", checkout);
      if (signup !== null) tracker.track(signup);
      return tracker.flush();
    }, [run.landing, run.checkout, visit.signsUp ? run.signup : null] as const);
    // The demo page's own pageview, the landing, the checkout and the signup.
    return await acceptedEvents(collected, visit.signsUp ? 4 : 3);
  } finally {
    await visitor.close();
  }
}

/** Every visit of the run, then the wait until the reports hold them all. */
export async function sendVisits(browser: Browser, request: APIRequestContext, stand: DemoStand, run: JourneyRun, visits: readonly JourneyVisit[]): Promise<void> {
  let acceptedBy = new Date(0);
  for (const visit of visits) acceptedBy = await walk(browser, stand, run, visit);
  await waitForWatermark(request, stand, acceptedBy);
}

/** `createGoal` in the demo project. */
export async function createLiveGoal(request: APIRequestContext, stand: DemoStand, input: { readonly name: string; readonly match: StepMatch }): Promise<LiveItem> {
  const response = await request.post(`${projectApi(stand)}/goals`, { headers: await unsafeHeaders(request), data: input });
  expect(response.status(), `createGoal: ${await response.text()}`).toBe(201);
  return idSchema.parse(await response.json());
}

/** `createFunnel` in the demo project. */
export async function createLiveFunnel(
  request: APIRequestContext, stand: DemoStand, input: { readonly name: string; readonly steps: readonly StepMatch[]; readonly window?: "visit" | "1h" | "6h" | "day" },
): Promise<LiveItem> {
  const response = await request.post(`${projectApi(stand)}/funnels`, { headers: await unsafeHeaders(request), data: input });
  expect(response.status(), `createFunnel: ${await response.text()}`).toBe(201);
  return idSchema.parse(await response.json());
}

/**
 * Deletes the run's goals and funnels that are still there — those a journey
 * made in the UI and did not get to delete, and those made through the API.
 */
export async function removeRunItems(request: APIRequestContext, stand: DemoStand, run: JourneyRun): Promise<void> {
  for (const kind of ["funnels", "goals"] as const) {
    const listed = await request.get(`${projectApi(stand)}/${kind}`);
    expect(listed.status(), `list ${kind}`).toBe(200);
    for (const item of listSchema.parse(await listed.json()).items.filter((entry) => entry.name.includes(run.id))) {
      const removed = await request.delete(`${projectApi(stand)}/${kind}/${item.id}`, { headers: await unsafeHeaders(request) });
      // 404: deleted meanwhile, which is what this wanted.
      expect([200, 204, 404], `delete ${kind} ${item.id}: ${await removed.text()}`).toContain(removed.status());
    }
  }
}

/** axe at WCAG 2.2 AA on the page as it stands. */
export async function expectNoAxeViolations(page: Page, screen: string): Promise<void> {
  const results = await new AxeBuilder({ page }).withTags(WCAG_AA).analyze();
  const found = results.violations.map((violation) => `${violation.id} (${violation.impact ?? "?"}): ${violation.nodes.map((node) => node.target.join(" ")).join(", ")}`);
  expect(found, `axe on ${screen}`).toEqual([]);
}
