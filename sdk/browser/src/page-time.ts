import { LIMITS } from './limits';
import { uuidv7 } from './uuid';
import type { ClientEvent } from './types';
type Page = Readonly<{ id: string; day: string; visibleMs: number; visibleSince: number | undefined; reportedMs: number; reports: number }>;
/**
 * The server's day is the project's local day, and the tracker does not know that
 * timezone. A page counts as today's only while both the UTC date and the browser's
 * date are unchanged: a change of either ends its reports (ADR-0011).
 */
export const dayKey = (wall = Date.now()): string => {
  const date = new Date(wall);
  return `${date.toISOString().slice(0, 10)} ${date.toDateString()}`;
};
export const isDocumentVisible = (): boolean => document.visibilityState !== 'hidden';
/**
 * Visible time of the current pageview (ADR-0011), on the monotonic clock only.
 * Each report carries the total so far, so a lost or repeated one does no harm.
 */
export class PageTime {
  private page: Page | undefined;
  constructor(private readonly enqueue: (report: ClientEvent, day: string) => boolean) {}
  start(id: string, wall: number, monotonic: number): void {
    this.page = { id, day: dayKey(wall), visibleMs: 0, visibleSince: isDocumentVisible() ? monotonic : undefined, reportedMs: 0, reports: 0 };
  }
  /** Ends the current page, or only the page of this pageview. */
  end(id = this.page?.id): void { if (this.page?.id === id) this.page = undefined; }
  resume(): void {
    if (this.page && this.page.visibleSince === undefined && isDocumentVisible()) this.page = { ...this.page, visibleSince: performance.now() };
  }
  /** Stops the clock and reports. `isLast`: the page is being left, so the reserved last report may be used. */
  pause(isLast: boolean, monotonic = performance.now()): void {
    if (!this.page) return;
    const { visibleSince, reportedMs, reports, day, id } = this.page;
    const visibleMs = Math.min(LIMITS.engagedMs, this.page.visibleMs + (visibleSince === undefined ? 0 : Math.max(0, monotonic - visibleSince)));
    this.page = { ...this.page, visibleMs, visibleSince: undefined };
    if (dayKey() !== day) { this.end(); return; }
    const engagedMs = Math.trunc(visibleMs);
    if (engagedMs - reportedMs < LIMITS.reportGainMs || reports >= LIMITS.pageReports - (isLast ? 0 : 1)) return;
    try {
      const report: ClientEvent = { schema_version: 1, event_id: uuidv7(), name: 'engagement', occurred_at: new Date(Date.now()).toISOString(), pageview_id: id, engaged_ms: engagedMs };
      if (this.enqueue(report, day)) this.page = { ...this.page, reportedMs: engagedMs, reports: reports + 1 };
    } catch { /* No CSPRNG: the total stays unreported and goes with the next report; the next pageview must not fail. */ }
  }
}
