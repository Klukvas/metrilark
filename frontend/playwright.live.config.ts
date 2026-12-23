import { defineConfig, devices } from "@playwright/test";

/** Explicit opt-in. No mock build, webServer, seeds or snapshot writes. */
export default defineConfig({
  testDir: "./e2e-live", testMatch: "**/*.live.spec.ts", fullyParallel: false,
  // One login of the demo owner for the whole run: the stand's login budget is in e2e-shared/live-session.ts.
  globalSetup: "./e2e-live/global-setup.ts",
  workers: 1, forbidOnly: true, retries: 0, timeout: 180_000, updateSnapshots: "none",
  reporter: [["list"]],
  use: { baseURL: process.env.METRILARK_LIVE_BASE_URL ?? "https://app.metrilark.localhost:8443", ignoreHTTPSErrors: true, trace: "off", screenshot: "off", video: "off" },
  projects: [{ name: "chromium-live", use: { ...devices["Desktop Chrome"] } }],
});
