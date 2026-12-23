"use client";

import { useCallback, useEffect, useRef, useState } from "react";

import { fieldError } from "@/lib/actions/messages";
import { useStepUp } from "@/lib/actions/step-up";
import { useCooldown } from "@/lib/actions/use-cooldown";
import { accessLossOf, ApiError } from "@/lib/api/errors";
import { useServices } from "@/lib/services";

export interface ActionState {
  readonly pending: boolean;
  readonly error: unknown;
  readonly remaining: number;
  readonly run: (operation: () => Promise<void>) => Promise<void>;
  readonly fieldError: (name: string) => string | undefined;
}

function isPrivatePath(pathname: string): boolean {
  return pathname === "/" || /^\/(?:account|organizations|o)(?:\/|$)/.test(pathname);
}

/**
 * Imperative mutation boundary: secret-bearing variables, closures and results
 * stay out of react-query's mutation cache. Queries still own all resource data.
 * The synchronous lock also rejects two submissions before React renders.
 */
export function useAction(): ActionState {
  const { loseAccess } = useServices();
  const stepUp = useStepUp();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [until, setUntil] = useState(0);
  const untilRef = useRef(0);
  const locked = useRef(false);
  const alive = useRef(true);
  const cancelChallenge = useRef<(() => void) | null>(null);
  const remaining = useCooldown(until);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; cancelChallenge.current?.(); cancelChallenge.current = null; };
  }, []);

  const run = useCallback(async (operation: () => Promise<void>): Promise<void> => {
    if (locked.current || Date.now() < untilRef.current) return;
    const startedInPrivateZone = isPrivatePath(window.location.pathname);
    locked.current = true;
    setPending(true); setError(null);
    const finish = () => {
      // The release closure captures the pending operation, which may contain
      // a password. Drop it on completion and on cancellation, not just unmount.
      cancelChallenge.current = null;
      locked.current = false;
      if (alive.current) setPending(false);
    };
    const perform = async (): Promise<void> => {
      if (alive.current) setError(null);
      try {
        await operation();
        finish();
      } catch (caught) {
        // Access loss affects the entire tab even if the originating form
        // disappeared while its request was in flight.
        const loss = accessLossOf(caught);
        // Keep the originating context if navigation unmounted the form.
        const privatePage = startedInPrivateZone || isPrivatePath(window.location.pathname);
        if (loss !== null && (loss === "not_member" || privatePage) && !(caught instanceof ApiError && caught.code === "invalid_credentials")) loseAccess(loss);
        if (!alive.current) { finish(); return; }
        setError(caught);
        if (caught instanceof ApiError && caught.status === 403 && caught.code === "reauth_required") {
          cancelChallenge.current = stepUp.request({ retry: perform, cancel: finish });
          return;
        }
        if (caught instanceof ApiError && (caught.status === 503 || caught.status === 429)) {
          // 429 retains the entire server deadline (project creation can be 24h).
          const wait = caught.status === 503 ? Math.min(caught.retryAfterMs, 60_000) : caught.retryAfterMs;
          untilRef.current = Date.now() + wait;
          setUntil(untilRef.current);
        }
        finish();
      }
    };
    await perform();
  }, [loseAccess, stepUp]);
  return { pending, error, remaining, run, fieldError: (name) => fieldError(error, name) };
}
