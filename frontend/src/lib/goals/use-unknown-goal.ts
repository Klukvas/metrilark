"use client";

import { useEffect, useRef } from "react";

import { useNotice } from "@/components/shell/notice";
import { dropUnknownGoal, UNKNOWN_GOAL_NOTICE, type ReportState } from "@/lib/url/report-state";
import type { ReportStateChange } from "@/lib/url/use-report-state";

/**
 * R10: a report asked with a goal that is gone answers 404 `not_found`; the
 * screen then replaces the URL with the same report without the goal and says
 * so, instead of staying on the error. Only once the project has loaded: before
 * that a 404 may be about the project itself, and the goal is not to blame.
 */

export interface UnknownGoalDrop {
  readonly state: ReportState;
  readonly update: (next: ReportState, change?: ReportStateChange) => void;
  /** The error of the report that took `state.goal`; null while there is none. */
  readonly error: unknown;
  readonly isProjectLoaded: boolean;
}

export function useUnknownGoalDrop({ state, update, error, isProjectLoaded }: UnknownGoalDrop): void {
  const notify = useNotice();
  // One drop per failure: the URL changes after a navigation, and a render in between must not notify twice.
  const handled = useRef<unknown>(null);
  useEffect(() => {
    if (!isProjectLoaded || handled.current === error) return;
    const next = dropUnknownGoal(state, error);
    if (next === null) return;
    handled.current = error;
    update(next, { history: "replace" });
    notify(UNKNOWN_GOAL_NOTICE);
  }, [state, update, error, isProjectLoaded, notify]);
}
