import { defineConfig, devices } from "@playwright/test";

/**
 * Playwright-gate CSP (ADR-0010 §5, §7). It runs against a production build
 * of the mock variant: `pnpm build:mock` first, then `pnpm e2e`.
 * The strict style policy is the default after the 1-08 all-screen gate.
 */
const PORT = 3107;

export default defineConfig({
  testDir: "./e2e",
  testMatch: "**/*.spec.ts",
  fullyParallel: false,
  workers: 1,
  forbidOnly: true,
  retries: 0,
  updateSnapshots: "none",
  // The gate runs only in the pinned Linux amd64 image (scripts/ci/steps.sh).
  // Both local macOS runs and CI compare the same baselines.
  snapshotPathTemplate: "{testDir}/reference-screens/linux/{arg}{ext}",
  // At most 100 pixels may differ, at Playwright's default per-pixel colour
  // threshold: enough for anti-aliasing after a Chromium or font update, too
  // few for a changed label, digit or moved block (1-14A council). An
  // absolute count, because a ratio grows with the long full-page shots.
  expect: { toHaveScreenshot: { maxDiffPixels: 100, animations: "disabled" } },
  reporter: [["list"]],
  use: {
    baseURL: `http://localhost:${PORT}`,
    trace: "retain-on-failure",
  },
  // In regular CI only Chromium; all browsers before a release (ADR-0009).
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
  // The standalone server is the artifact that is deployed (ADR-0009).
  webServer: {
    command:
      "node scripts/prepare-standalone.mjs && node .next/standalone/frontend/server.js",
    url: `http://localhost:${PORT}/login`,
    reuseExistingServer: process.env.METRILARK_E2E_EXISTING === "1",
    timeout: 60_000,
    env: {
      PORT: String(PORT),
      HOSTNAME: "localhost",
      // The mock build starts only in an explicitly allowed environment.
      METRILARK_ENV: "test",
    },
  },
});
