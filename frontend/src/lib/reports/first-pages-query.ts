import type { InfiniteData, UseInfiniteQueryResult } from "@tanstack/react-query";

import type { DataQuery } from "@/components/reports/data-block";

/**
 * An infinite query as a `DataBlock` reads it. A failed «Показать ещё» is not
 * a failed block: the pages already loaded stay, and the caller shows the
 * retry next to the button, so the next-page error is withheld here.
 */
export function firstPagesQuery<T>(query: UseInfiniteQueryResult<InfiniteData<T>>): DataQuery<InfiniteData<T>> {
  const isNextPageFailure = query.isFetchNextPageError;
  return {
    data: query.data,
    error: isNextPageFailure ? null : query.error,
    isError: query.isError && !isNextPageFailure,
    isFetching: query.isFetching,
    isPlaceholderData: query.isPlaceholderData,
    errorUpdatedAt: query.errorUpdatedAt,
    refetch: query.refetch,
  };
}
