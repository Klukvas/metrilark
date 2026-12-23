import { rm } from "node:fs/promises";
import path from "node:path";
import { chromium, type FullConfig } from "@playwright/test";

import { DEMO_SESSION_ENV } from "../e2e-shared/live-session";
import { demoStand, loginDemo } from "../e2e-shared/report-live-flow";

/**
 * The live run's one login of the demo owner (budget: `e2e-shared/live-session.ts`).
 * Runs without the demo stand's values (the light stacks of the gate specs)
 * log nobody in. The session file lives in the run's output directory, which
 * Playwright empties before this setup, and is removed after the run.
 */
export default async function globalSetup(config: FullConfig): Promise<(() => Promise<void>) | undefined> {
  if (!process.env.METRILARK_LIVE_DEMO_EMAIL) return undefined;
  const [project] = config.projects;
  if (project === undefined) throw new Error("playwright.live.config.ts has no project");
  const { baseURL } = project.use;
  if (baseURL === undefined) throw new Error("playwright.live.config.ts sets no baseURL");
  const file = path.join(project.outputDir, "live-session", "demo-owner.json");
  const browser = await chromium.launch();
  try {
    const context = await browser.newContext({ baseURL, ignoreHTTPSErrors: true });
    await loginDemo(await context.newPage(), demoStand());
    await context.storageState({ path: file });
  } finally {
    await browser.close();
  }
  process.env[DEMO_SESSION_ENV] = file;
  return () => rm(path.dirname(file), { recursive: true, force: true });
}
