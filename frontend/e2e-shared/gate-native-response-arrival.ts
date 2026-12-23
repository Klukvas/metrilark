import type { Request } from "@playwright/test";
import type { createGateRouteDrain } from "./gate-route-drain";

type Arrival = {
  readonly deadline: number;
  readonly release: () => void;
  readonly timer: ReturnType<typeof setTimeout>;
  readonly pending: boolean;
};

/** Native requests have no route callback, but their response must reach the cutoff. */
export function createGateNativeResponseArrival(drain: ReturnType<typeof createGateRouteDrain>,
  missing: (entry: Request, cancelled: boolean) => void) {
  const arrivals = new Map<Request, Arrival>();
  function release(entry: Request): void {
    const arrival = arrivals.get(entry);
    if (!arrival?.pending) return;
    clearTimeout(arrival.timer);
    arrivals.set(entry, { ...arrival, pending: false });
    arrival.release();
  }
  return {
    expect(entry: Request, deadline: number): void {
      if (arrivals.has(entry)) return;
      let resolve = (): void => {};
      const pending = new Promise<void>((done) => { resolve = done; });
      const timer = setTimeout(() => {
        if (!arrivals.get(entry)?.pending) return;
        missing(entry, false);
        release(entry);
      }, Math.max(0, deadline - Date.now()));
      arrivals.set(entry, { deadline, release: resolve, timer, pending: true });
      void drain.track(pending);
    },
    pending: (entry: Request): boolean => arrivals.get(entry)?.pending === true,
    claim(entry: Request, work: (deadline: number) => Promise<void>): Promise<void> | undefined {
      const arrival = arrivals.get(entry);
      if (!arrival?.pending) return undefined;
      // Both native capture and an early installed handler register their work
      // before releasing arrival, so stop cannot slip between the two phases.
      const active = drain.track(work(arrival.deadline));
      release(entry);
      return active;
    },
    cancel(entry: Request): void {
      if (!arrivals.get(entry)?.pending) return;
      missing(entry, true);
      release(entry);
    },
  };
}
