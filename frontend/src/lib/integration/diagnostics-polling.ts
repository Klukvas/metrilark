"use client";

import { useCallback, useEffect, useReducer } from "react";

import type { Diagnostics } from "@/lib/reports/types";

/**
 * How the connection screen polls `getDiagnostics` (stage-4-screens.md,
 * «Диагностика»; 4-03 R10): every 5 s while a check is active, every 30 s
 * otherwise, and not at all 10 minutes after the last change — the screen then
 * offers «Проверить ещё раз». A hidden tab is not polled (react-query's
 * `refetchIntervalInBackground` stays off).
 *
 * A change is a new status or a new set of active checks: issuing a token adds
 * an active check without changing the status (`Diagnostics.status`, «Активный
 * токен без результата статус не меняет»), and that new check must be watched.
 */

export const ACTIVE_CHECK_INTERVAL_MS = 5_000;
export const IDLE_INTERVAL_MS = 30_000;
export const POLLING_WINDOW_MS = 10 * 60_000;

export function diagnosticsPollInterval(data: Diagnostics | undefined): number {
  return data !== undefined && data.active_checks.length > 0 ? ACTIVE_CHECK_INTERVAL_MS : IDLE_INTERVAL_MS;
}

/** What the screen watches for a change: the status and the active checks, in a stable order. */
function signatureOf(data: Diagnostics | undefined): string {
  if (data === undefined) return "";
  const checks = data.active_checks.map((check) => `${check.source_class}@${check.expires_at}`).sort();
  return [data.status, ...checks].join("|");
}

interface PollingWindowState {
  readonly signature: string;
  /** Grows with every change and every restart: each value is one 10-minute window. */
  readonly generation: number;
  readonly expiredGeneration: number | null;
}

type PollingWindowAction =
  | { readonly type: "observe"; readonly signature: string }
  | { readonly type: "restart" }
  | { readonly type: "expire"; readonly generation: number };

const INITIAL_WINDOW: PollingWindowState = { signature: "", generation: 0, expiredGeneration: null };

function pollingWindowReducer(state: PollingWindowState, action: PollingWindowAction): PollingWindowState {
  switch (action.type) {
    case "observe":
      return action.signature === state.signature ? state : { ...state, signature: action.signature, generation: state.generation + 1 };
    case "restart":
      return { ...state, generation: state.generation + 1 };
    case "expire":
      return action.generation === state.generation ? { ...state, expiredGeneration: action.generation } : state;
  }
}

export interface PollingWindow {
  /** Ten minutes passed without a change: no more polling until a change or `restart`. */
  readonly stopped: boolean;
  /**
   * Records the latest answer. Call it during render with the query's data:
   * a change starts a new window before the effects of this render run.
   */
  readonly observe: (data: Diagnostics | undefined) => void;
  /** «Проверить ещё раз»: a new 10-minute window; the caller asks for the diagnostics itself. */
  readonly restart: () => void;
}

/**
 * The 10-minute window as React state. It is declared before the query (whose
 * `refetchInterval` depends on `stopped`) and fed the query's data afterwards
 * through `observe`, React's pattern for state derived from a previous render.
 */
export function usePollingWindow(): PollingWindow {
  const [state, dispatch] = useReducer(pollingWindowReducer, INITIAL_WINDOW);
  const { generation, signature } = state;
  useEffect(() => {
    const timer = setTimeout(() => dispatch({ type: "expire", generation }), POLLING_WINDOW_MS);
    return () => clearTimeout(timer);
  }, [generation]);
  const observe = (data: Diagnostics | undefined) => {
    const next = signatureOf(data);
    if (next !== signature) dispatch({ type: "observe", signature: next });
  };
  const restart = useCallback(() => dispatch({ type: "restart" }), []);
  return { stopped: state.expiredGeneration === generation, observe, restart };
}
