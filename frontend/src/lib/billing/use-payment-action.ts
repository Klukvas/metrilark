"use client";

import { useCallback, useState } from "react";

import { useAction, type ActionState } from "@/lib/actions/use-action";
import { useCooldown } from "@/lib/actions/use-cooldown";
import { ApiError } from "@/lib/api/errors";

/**
 * `useAction` for payment requests (4-05 S5, S6). One difference: 503
 * `billing_restoring` is a restore, not an outage (A2-14) — nothing repeats
 * by itself and the button waits the whole `Retry-After`, where `useAction`
 * caps a 503 wait at a minute.
 */

export type PaymentAction = Pick<ActionState, "pending" | "error" | "remaining" | "run">;

const isRestoring = (error: unknown): error is ApiError => error instanceof ApiError && error.code === "billing_restoring";

export function usePaymentAction(): PaymentAction {
  const action = useAction();
  const [restoringUntil, setRestoringUntil] = useState(0);
  const restoringLeft = useCooldown(restoringUntil);
  const { run: runAction } = action;
  const run = useCallback((operation: () => Promise<void>) => runAction(async () => {
    try {
      await operation();
    } catch (error) {
      if (isRestoring(error)) setRestoringUntil(Date.now() + error.retryAfterMs);
      throw error;
    }
  }), [runAction]);
  return { pending: action.pending, error: action.error, remaining: Math.max(action.remaining, restoringLeft), run };
}
