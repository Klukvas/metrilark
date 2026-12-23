import { shiftDate, todayIn } from "@/lib/url/period";

/**
 * The server applies a new timezone at the next local midnight of the current
 * one (ADR-0005 п. 3). The mock computes that instant the same way, so the
 * settings screen shows the waiting change as it will in production.
 */

/** Milliseconds the zone is ahead of UTC at this instant. */
function offsetAt(timeZone: string, instant: number): number {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone, hourCycle: "h23", year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit",
  }).formatToParts(new Date(instant));
  const part = (type: Intl.DateTimeFormatPartTypes) => Number(parts.find((item) => item.type === type)?.value);
  const local = Date.UTC(part("year"), part("month") - 1, part("day"), part("hour"), part("minute"), part("second"));
  return local - Math.floor(instant / 1000) * 1000;
}

export function nextLocalMidnight(timeZone: string, now: Date): string {
  const wallClock = Date.parse(`${shiftDate(todayIn(timeZone, now), 1)}T00:00:00Z`);
  // A second pass settles a midnight on the other side of a DST switch.
  const first = wallClock - offsetAt(timeZone, wallClock);
  const instant = wallClock - offsetAt(timeZone, first);
  return new Date(instant).toISOString().replace(".000Z", "Z");
}
