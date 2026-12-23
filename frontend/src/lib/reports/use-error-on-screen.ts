"use client";

import { useState } from "react";

/** What `useErrorOnScreen` reads from a `useQuery` result. */
export interface FailingQuery {
  readonly data: unknown;
  readonly isPlaceholderData: boolean;
  readonly error: unknown;
  readonly isError: boolean;
  readonly errorUpdatedAt: number;
}

export interface ErrorOnScreen {
  readonly error: unknown;
  /** When the error arrived (react-query `errorUpdatedAt`). */
  readonly errorUpdatedAt: number;
}

/**
 * The error a report block shows, kept through a repeat of the same query.
 *
 * react-query 5 puts a query without data of its own back into `pending` and
 * clears `error` for as long as it is asked again. Shown as is, a failed block
 * would blink into a skeleton on every repeat, its failure view would mount
 * anew (losing the count of automatic repeats, D4) and its alert would be
 * announced again. A fetch keeps `errorUpdatedAt`, so a pending query with the
 * very `errorUpdatedAt` of the last error is that query being repeated: the
 * error stays until the repeat settles. Another scope's query never has it, and
 * shows its own loading state.
 */
export function useErrorOnScreen(query: FailingQuery): ErrorOnScreen | null {
  const [last, setLast] = useState<ErrorOnScreen | null>(null);
  if (query.isError) {
    const current = { error: query.error, errorUpdatedAt: query.errorUpdatedAt };
    // Remembered during render (React's «storing information from previous renders»), so no frame shows the skeleton.
    if (last === null || last.error !== current.error || last.errorUpdatedAt !== current.errorUpdatedAt) setLast(current);
    return current;
  }
  const hasOwnData = query.data !== undefined && !query.isPlaceholderData;
  return !hasOwnData && last !== null && last.errorUpdatedAt === query.errorUpdatedAt ? last : null;
}
