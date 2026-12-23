"use client";

import { useEffect, useState } from "react";

const MINUTE_MS = 60_000;

/** The current time, read once on mount and then every minute: deadlines on screen pass without a reload. */
export function useNow(intervalMs: number = MINUTE_MS): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(timer);
  }, [intervalMs]);
  return now;
}
