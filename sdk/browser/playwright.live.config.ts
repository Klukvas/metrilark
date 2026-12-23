import { defineConfig, devices } from '@playwright/test';

/** Opt-in only: the caller owns Caddy, the real ingest processes and databases. */
export default defineConfig({
  testDir: './e2e',
  // *.live.ts deliberately does not match the normal config's *.spec.ts discovery.
  testMatch: '**/*.live.ts',
  fullyParallel: false,
  workers: 1,
  forbidOnly: true,
  retries: 0,
  timeout: 120_000,
  updateSnapshots: 'none',
  reporter: 'list',
  use: {
    ...devices['Desktop Chrome'],
    headless: true,
    ignoreHTTPSErrors: true,
    serviceWorkers: 'block',
    trace: 'off',
    screenshot: 'off',
    video: 'off',
    launchOptions: {
      args: [
        '--no-proxy-server',
        // Context TLS overrides end with the frame; detached keepalive beacons
        // still need to reach this live fixture's Caddy internal CA.
        '--ignore-certificate-errors',
        '--host-resolver-rules=MAP example.com 127.0.0.1, MAP ingest.metrilark.localhost 127.0.0.1, EXCLUDE localhost',
      ],
    },
  },
  projects: [{ name: 'chromium-live', use: { browserName: 'chromium' } }],
});
