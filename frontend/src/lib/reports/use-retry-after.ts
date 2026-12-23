"use client";

import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";

/**
 * How a failed report repeats itself after `Retry-After` (decision D4):
 * `limited` — `temporarily_unavailable`, up to `AUTO_RETRY_CYCLES` more cycles
 * after the transport's own repeats; `while_visible` — `reports_restoring`,
 * for as long as the tab is visible, because a restore takes a while; `none` —
 * the user presses «Повторить» (the organization queue was already repeated by
 * the query, D5).
 */
export type AutoRetryPolicy = "none" | "limited" | "while_visible";

export const AUTO_RETRY_CYCLES = 3;
const SECOND_MS = 1_000;

export interface RetryAfterOptions {
  /** Epoch millisecond before which no request may start (`ReportFailure.retryAt`). */
  readonly retryAt: number;
  readonly onRetry: () => void;
  readonly policy: AutoRetryPolicy;
  /** A repeat is in flight (react-query `isFetching`): nothing is scheduled meanwhile. */
  readonly isRetrying: boolean;
}

export interface RetryAfterState {
  /** Whole seconds until `retryAt`, 0 once it has passed. */
  readonly secondsLeft: number;
  /** «Повторить» is allowed: `retryAt` has passed and no repeat is in flight. */
  readonly canRetry: boolean;
  /** The next repeat starts by itself at `retryAt`. */
  readonly willAutoRetry: boolean;
  /** Manual repeat; does nothing before `retryAt`. */
  readonly retry: () => void;
}

function subscribeToVisibility(onChange: () => void): () => void {
  document.addEventListener("visibilitychange", onChange);
  return () => document.removeEventListener("visibilitychange", onChange);
}

const isDocumentVisible = (): boolean => document.visibilityState === "visible";
// Server rendering has no tab to hide; the client value takes over on hydration.
const isVisibleOnServer = (): boolean => true;

/** The clock as React state: re-reads `Date.now()` once a second until `retryAt` has passed. */
function useClockUntil(retryAt: number): number {
  // A new object per tick: a clock that stood still between two ticks (a
  // suspended machine, a frozen test clock) still re-arms the next tick, so a
  // later jump past `retryAt` is seen instead of the countdown stopping for good.
  const [tick, setTick] = useState(() => ({ now: Date.now() }));
  useEffect(() => {
    if (tick.now >= retryAt) return;
    const remaining = retryAt - Date.now();
    // Tick on whole-second boundaries of the countdown, and at once when the
    // state is behind a `retryAt` that has already passed.
    const delay = remaining <= 0 ? 0 : remaining % SECOND_MS || SECOND_MS;
    const timer = setTimeout(() => setTick({ now: Date.now() }), delay);
    return () => clearTimeout(timer);
  }, [tick, retryAt]);
  return tick.now;
}

/** A timer for the next request of a failed report: never earlier than `retryAt`, and at most once per `retryAt`. */
export function useRetryAfter({ retryAt, onRetry, policy, isRetrying }: RetryAfterOptions): RetryAfterState {
  const now = useClockUntil(retryAt);
  const isVisible = useSyncExternalStore(subscribeToVisibility, isDocumentVisible, isVisibleOnServer);
  const [autoCycles, setAutoCycles] = useState(0);
  const onRetryRef = useRef(onRetry);
  const firedForRef = useRef<number | null>(null);
  useEffect(() => {
    onRetryRef.current = onRetry;
  }, [onRetry]);

  const isAutoAllowed = policy === "limited" ? autoCycles < AUTO_RETRY_CYCLES : policy === "while_visible" && isVisible;
  const willAutoRetry = isAutoAllowed && !isRetrying;

  useEffect(() => {
    if (!willAutoRetry || firedForRef.current === retryAt) return;
    const timer = setTimeout(() => {
      firedForRef.current = retryAt;
      setAutoCycles((cycles) => cycles + 1);
      onRetryRef.current();
    }, Math.max(0, retryAt - Date.now()));
    return () => clearTimeout(timer);
  }, [willAutoRetry, retryAt]);

  const isDue = now >= retryAt;
  const canRetry = isDue && !isRetrying;
  const retry = useCallback(() => {
    if (Date.now() < retryAt || isRetrying) return;
    firedForRef.current = retryAt;
    onRetryRef.current();
  }, [retryAt, isRetrying]);

  return { secondsLeft: isDue ? 0 : Math.ceil((retryAt - now) / SECOND_MS), canRetry, willAutoRetry, retry };
}
