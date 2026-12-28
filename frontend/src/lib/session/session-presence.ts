import { queryOptions, type QueryClient } from "@tanstack/react-query";

import { unwrap, type ApiClient } from "@/lib/api/client";
import { queryKeys } from "@/lib/query/keys";

/**
 * Asks whether the visitor of `/` is signed in. A 401 is an ordinary answer
 * here («show the start page»), so it must not reach the cache's error handler,
 * which would send the page to `/login`. The exception is a tab that already
 * held a session: there the 401 is the end of that session and takes the usual
 * way out, wiping the client data.
 */
export function sessionPresenceQueryOptions(api: ApiClient, queryClient: QueryClient) {
  return queryOptions({
    queryKey: queryKeys.sessionPresence(),
    queryFn: async ({ signal }) => {
      const answer = await api.GET("/session", { signal });
      const hadSession = queryClient.getQueryData(queryKeys.session()) !== undefined;
      if (answer.response.status === 401 && !hadSession) return false;
      const session = unwrap(answer);
      signal.throwIfAborted();
      // The redirect reads this entry at once instead of waiting for a second answer.
      queryClient.setQueryData(queryKeys.session(), session);
      return true;
    },
  });
}
