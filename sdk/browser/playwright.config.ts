import { defineConfig, devices } from '@playwright/test';
export default defineConfig({ testDir: './e2e', fullyParallel: false, workers: 1, retries: 0, reporter: 'list', use: { ...devices['Desktop Chrome'], baseURL: 'http://localhost:3184', headless: true }, webServer: { command: 'node test/mock-server.mjs', url: 'http://localhost:3184/health', reuseExistingServer: false, timeout: 15000 } });
