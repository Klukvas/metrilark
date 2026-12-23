import type { QueryClient, QueryKey } from "@tanstack/react-query";

import { differsOnlyInFilters } from "@/lib/query/keys";

/**
 * Generation guard for the client cache.
 *
 * Every reset of client data (organization switch, logout, 401, 403
 * `not_member`, new `authz_version`) advances the epoch. A query started under
 * an older epoch may still resolve after `clear()`; its result must not land
 * in the fresh cache, or data of the previous organization or of revoked
 * access would reappear. Such a result is discarded by throwing.
 */
export class CacheEpoch {
  #value = 0;

  current(): number {
    return this.#value;
  }

  advance(): number {
    this.#value += 1;
    return this.#value;
  }
}

export class StaleEpochError extends Error {
  constructor() {
    super("Response belongs to a cleared cache generation");
    this.name = "StaleEpochError";
  }
}

/** Wraps a query function so a result from an older epoch is never stored. */
export function guardEpoch<T>(epoch: CacheEpoch, run: (signal: AbortSignal) => Promise<T>) {
  return async ({ signal }: { signal: AbortSignal }): Promise<T> => {
    const startedAt = epoch.current();
    const result = await run(signal);
    if (epoch.current() !== startedAt) {
      throw new StaleEpochError();
    }
    return result;
  };
}

/**
 * Drops everything the client knows: cancels running queries first so their
 * late answers hit the epoch guard, then empties the cache.
 */
export async function resetClientData(queryClient: QueryClient, epoch: CacheEpoch): Promise<void> {
  epoch.advance();
  await queryClient.cancelQueries();
  queryClient.clear();
}

/**
 * `placeholderData` that keeps the previous result only while the filters
 * change (plan, «Карта экранов и контекст»). A change of project,
 * environment, period, timezone or comparison shows a loading state instead.
 */
export function keepPreviousWhileFiltering(currentKey: QueryKey) {
  return <T,>(previousData: T | undefined, previousQuery: { readonly queryKey: QueryKey } | undefined): T | undefined =>
    differsOnlyInFilters(previousQuery?.queryKey, currentKey) ? previousData : undefined;
}
