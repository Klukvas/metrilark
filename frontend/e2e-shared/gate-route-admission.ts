import type { Request } from "@playwright/test";
import type { createGateRouteDrain } from "./gate-route-drain";

type Reservation = {
  readonly deadline: number;
  readonly release: () => void;
  readonly timer: ReturnType<typeof setTimeout>;
  readonly state: "reserved" | "claimed" | "cancelled" | "expired";
};

/** Request admission must be visible to stop before a separate route event. */
export function createGateRouteAdmission(drain: ReturnType<typeof createGateRouteDrain>,
  cancelled: (entry: Request) => void, expired: (entry: Request) => void) {
  const reservations = new Map<Request, Reservation>();
  function settle(entry: Request, state: Reservation["state"]): void {
    const reservation = reservations.get(entry);
    if (!reservation || reservation.state !== "reserved") return;
    clearTimeout(reservation.timer);
    reservations.set(entry, { ...reservation, state });
    reservation.release();
  }
  return {
    reserve(entry: Request, deadline: number): void {
      if (reservations.has(entry)) return;
      let release = (): void => {};
      const pending = new Promise<void>((resolve) => { release = resolve; });
      const timer = setTimeout(() => {
        if (reservations.get(entry)?.state !== "reserved") return;
        expired(entry);
        settle(entry, "expired");
      }, Math.max(0, deadline - Date.now()));
      reservations.set(entry, { deadline, release, timer, state: "reserved" });
      void drain.track(pending);
    },
    state: (entry: Request) => reservations.get(entry)?.state,
    claim(entry: Request, work: (deadline: number) => Promise<void>): Promise<void> | undefined {
      const reservation = reservations.get(entry);
      if (reservation?.state !== "reserved") return undefined;
      // Register active work synchronously before releasing the drain's slot.
      const active = drain.track(work(reservation.deadline));
      settle(entry, "claimed");
      return active;
    },
    cancel(entry: Request): void {
      if (reservations.get(entry)?.state !== "reserved") return;
      cancelled(entry);
      settle(entry, "cancelled");
    },
  };
}
