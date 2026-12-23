import type { InvalidateQueryFilters, QueryClient } from "@tanstack/react-query";

/**
 * Marks what a write made stale and asks it again: use it instead of a bare
 * `invalidateQueries` after a write.
 *
 * A first read still in flight was asked before the write. `invalidateQueries`
 * does not restart a fetch of a query that has no data yet, it joins it, and
 * that answer then counts as fresh: the screen keeps showing the world as it was
 * before the write (no new goal, a revoked session still listed). Such reads are
 * cancelled first, so the read that settles is one asked after the write. A
 * query that already has data is refetched as `invalidateQueries` always did;
 * one without observers is only marked stale.
 *
 * Known edge: a read waiting out a 429 backoff is in flight too, so a write made
 * during the wait restarts it at once — at most once per user write.
 */
export async function refreshAfterWrite(queryClient: QueryClient, filters: InvalidateQueryFilters): Promise<void> {
  await queryClient.cancelQueries(filters);
  await queryClient.invalidateQueries(filters);
}
