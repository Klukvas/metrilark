import { queryOptions } from "@tanstack/react-query";

import { unwrap, type ApiClient } from "@/lib/api/client";
import { queryKeys } from "@/lib/query/keys";

/** ADR-0003 п. 6: poll every 30 s while the tab is visible, and on focus. */
export const SESSION_POLL_MS = 30_000;

export function sessionQueryOptions(api: ApiClient) {
  return queryOptions({
    queryKey: queryKeys.session(),
    queryFn: async ({ signal }) => unwrap(await api.GET("/session", { signal })),
    staleTime: 0,
    refetchInterval: SESSION_POLL_MS,
    refetchIntervalInBackground: false,
    refetchOnWindowFocus: "always",
  });
}
