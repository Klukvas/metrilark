import { randomBytes } from "node:crypto";
import { expect, type APIRequestContext, type Browser } from "@playwright/test";
import { z } from "zod";

import { acceptedEvents, demoPage, ingestResults, newVisitor, type DemoStand } from "./report-live-flow";

/**
 * The live key registry (4-13 S9): property keys of this run sent from the
 * demo site, and the registry read through the API. A key reaches the
 * registry on the worker's registry pass, which the journey runs at once
 * with the stand's lever (`registry-lever.ts`, 4-13 B1) instead of waiting
 * for the next UTC hour.
 */

const EVENT_NAME = "registry_check";
const REGISTRY_TIMEOUT_MS = 30_000;

const registrySchema = z.object({
  items: z.array(z.object({ key: z.string(), status: z.string() }).passthrough()),
  property_key_hold: z.object({ held_at: z.string() }).strict().nullable(),
}).passthrough();

export type LiveRegistry = z.infer<typeof registrySchema>;

/** A key of this run: `s9_` and lower-case letters, a name the SDK and ingest accept as it is. */
export function runKey(): string {
  return `s9_${[...randomBytes(10)].map((byte) => String.fromCharCode(97 + (byte % 26))).join("")}`;
}

export const propertyKeysPath = (stand: DemoStand): string => `/o/${stand.organization}/p/${stand.project}/settings/properties`;

/** One visitor's custom event that carries every key; returns the moment after ingest accepted it. */
export async function sendKeys(browser: Browser, stand: DemoStand, keys: readonly string[]): Promise<Date> {
  const visitor = await newVisitor(browser);
  try {
    const page = await visitor.newPage();
    const collected = ingestResults(page, stand);
    await page.goto(demoPage(stand, "/"));
    await page.waitForFunction(() => "metrilark" in window);
    await page.evaluate(([name, sent]) => {
      const tracker = (window as unknown as { metrilark: { track: (event: string, properties: Record<string, string>) => unknown; flush: () => Promise<void> } }).metrilark;
      tracker.track(name, Object.fromEntries(sent.map((key) => [key, "x"])));
      return tracker.flush();
    }, [EVENT_NAME, keys] as const);
    // The demo page's own pageview and the event.
    return await acceptedEvents(collected, 2);
  } finally {
    await visitor.close();
  }
}

/** listPropertyKeys of the demo project's production environment. */
export async function registryOf(request: APIRequestContext, stand: DemoStand): Promise<LiveRegistry> {
  const response = await request.get(`/api/v1/orgs/${stand.organization}/projects/${stand.project}/properties?environment=production`);
  expect(response.status(), `listPropertyKeys: ${await response.text()}`).toBe(200);
  return registrySchema.parse(await response.json());
}

/** The status of `key` in the registry, or null while it is not listed. */
export async function keyStatus(request: APIRequestContext, stand: DemoStand, key: string): Promise<string | null> {
  return (await registryOf(request, stand)).items.find((item) => item.key === key)?.status ?? null;
}

/** Waits until the registry lists every key (the pass has written them). */
export async function waitForKeys(request: APIRequestContext, stand: DemoStand, keys: readonly string[]): Promise<void> {
  await expect.poll(async () => {
    const listed = new Set((await registryOf(request, stand)).items.map((item) => item.key));
    return keys.filter((key) => !listed.has(key));
  }, { timeout: REGISTRY_TIMEOUT_MS, message: "the registry lists the run's keys" }).toEqual([]);
}
