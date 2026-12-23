"use client";

import { useCallback, useSyncExternalStore } from "react";

import { todayIn } from "@/lib/url/period";

/**
 * «Today» in a project's time zone as one shared fact.
 *
 * The reports count a preset period back from today, and the dates are part of
 * every query key. Read from `new Date()` on each render, the dates would roll at
 * whatever render came after midnight, the header and a block could disagree for
 * a while, and a block in the middle of work would be remounted. Here the day
 * advances in one place: a timer that fires exactly at the zone's midnight (and a
 * check when a hidden tab or a sleeping machine wakes up), and every screen that
 * reads it re-renders in the same commit.
 */

const DAY_LOOKAHEAD_MS = 26 * 3_600_000;
/** A timer that fired a moment early asks again, but not in a tight loop. */
const MIN_WAIT_MS = 10;
/** A suspended machine wakes with no event on a tab that stayed visible: the day is rechecked this often. */
export const RECHECK_INTERVAL_MS = 60_000;

/**
 * Milliseconds from `now` until the first instant on another calendar day in
 * `timeZone`. The zone's own rules decide it, a 23- or 25-hour day included, so
 * it is searched for rather than computed from the wall clock.
 */
export function msUntilNextDay(timeZone: string, now: Date): number {
  const today = todayIn(timeZone, now);
  const start = now.getTime();
  let low = 0;
  let high = DAY_LOOKAHEAD_MS;
  if (todayIn(timeZone, new Date(start + high)) === today) return high;
  while (high - low > 1) {
    const middle = Math.floor((low + high) / 2);
    if (todayIn(timeZone, new Date(start + middle)) === today) low = middle;
    else high = middle;
  }
  return high;
}

interface TodayEntry {
  today: string;
  /** The day before the last change, while the screens that saw it are still mounted. */
  previous: string | null;
  readonly listeners: Set<() => void>;
  timer: ReturnType<typeof setTimeout> | null;
  readonly recheck: ReturnType<typeof setInterval>;
  readonly refresh: () => void;
  readonly dispose: () => void;
}

const entries = new Map<string, TodayEntry>();

function createEntry(timeZone: string): TodayEntry {
  const listeners = new Set<() => void>();
  const entry: TodayEntry = {
    today: todayIn(timeZone, new Date()), previous: null, listeners, timer: null,
    recheck: setInterval(() => entry.refresh(), RECHECK_INTERVAL_MS),
    refresh: () => {
      const now = new Date();
      const today = todayIn(timeZone, now);
      if (today !== entry.today) {
        entry.previous = entry.today;
        entry.today = today;
        listeners.forEach((notify) => notify());
      }
      schedule(now);
    },
    dispose: () => {
      if (entry.timer !== null) clearTimeout(entry.timer);
      clearInterval(entry.recheck);
      window.removeEventListener("pageshow", entry.refresh);
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("focus", entry.refresh);
    },
  };
  function schedule(now: Date): void {
    if (entry.timer !== null) clearTimeout(entry.timer);
    entry.timer = setTimeout(entry.refresh, Math.max(MIN_WAIT_MS, msUntilNextDay(timeZone, now)));
  }
  function onVisibility(): void {
    if (document.visibilityState === "visible") entry.refresh();
  }
  // A background tab throttles timers and a sleeping machine stops them: look again when the page is back.
  document.addEventListener("visibilitychange", onVisibility);
  window.addEventListener("focus", entry.refresh);
  window.addEventListener("pageshow", entry.refresh);
  schedule(new Date());
  return entry;
}

function subscribe(timeZone: string, notify: () => void): () => void {
  const entry = entries.get(timeZone) ?? createEntry(timeZone);
  entries.set(timeZone, entry);
  entry.listeners.add(notify);
  return () => {
    entry.listeners.delete(notify);
    if (entry.listeners.size === 0) {
      entry.dispose();
      entries.delete(timeZone);
    }
  };
}

/** Today's date (`YYYY-MM-DD`) in `timeZone`; changes once per day, at that zone's midnight. */
export function useProjectToday(timeZone: string): string {
  const subscribeTo = useCallback((notify: () => void) => subscribe(timeZone, notify), [timeZone]);
  // A string is its own snapshot: before the first subscription the clock is read, after it the shared value.
  const read = useCallback(() => entries.get(timeZone)?.today ?? todayIn(timeZone, new Date()), [timeZone]);
  return useSyncExternalStore(subscribeTo, read, read);
}

/** The change of day the screens of this zone have just lived through, or null if none since they mounted. */
export function lastDayChange(timeZone: string): { readonly from: string; readonly to: string } | null {
  const entry = entries.get(timeZone);
  return entry === undefined || entry.previous === null ? null : { from: entry.previous, to: entry.today };
}
