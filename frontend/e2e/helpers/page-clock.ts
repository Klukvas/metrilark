import type { Page } from "@playwright/test";

/**
 * Where the page clock of a mock-build spec starts.
 *
 * The reports ask for a period counted back from «today» in the project's time
 * zone (Europe/Kyiv), and the dates are part of the query key. A page clock that
 * began at the real time of day would roll to the next day during a run started
 * in the last minutes before Kyiv (or UTC, or month-end) midnight, and the
 * screen would rightly ask again for the new dates: a request the specs' counters
 * do not mean to see. Eleven in the morning in Kyiv is far from every edge.
 */
export const PAGE_CLOCK_START = new Date("2026-12-15T09:00:00Z");

/** Installs the page clock at `PAGE_CLOCK_START` (or at `at`, for a spec about the day's edge); it keeps running at real speed until a spec moves it. */
export async function startPageClock(page: Page, at: Date = PAGE_CLOCK_START): Promise<void> {
  await page.clock.install({ time: at });
}
