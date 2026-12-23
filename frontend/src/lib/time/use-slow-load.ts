"use client";

import { useEffect, useState } from "react";

/** After this long a skeleton is no longer «just a moment»: the screen says it is still working (QA D-15). */
export const SLOW_LOAD_AFTER_MS = 5_000;

/**
 * True once the loading run `runKey` has lasted `delayMs`. A new run (another
 * scope behind the same, still mounted skeleton) starts the count again.
 */
export function useSlowLoad(runKey: string = "", delayMs: number = SLOW_LOAD_AFTER_MS): boolean {
  const [slowRun, setSlowRun] = useState<string | null>(null);
  useEffect(() => {
    const timer = setTimeout(() => { setSlowRun(runKey); }, delayMs);
    return () => { clearTimeout(timer); };
  }, [runKey, delayMs]);
  return slowRun === runKey;
}
