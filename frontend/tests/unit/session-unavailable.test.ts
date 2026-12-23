import { afterEach, expect, it, vi } from "vitest";

import { mockSession } from "../../fixtures/dto/session";
import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { createServices } from "@/lib/services";
import { sessionQueryOptions } from "@/lib/session/session-query";

afterEach(() => vi.restoreAllMocks());

it("503 getSession/getMe preserves the previous session, cached user and epoch", async () => {
  let unavailable = false;
  const fetcher = vi.fn((request: Request) => Promise.resolve(unavailable
    ? Response.json({ code: "temporarily_unavailable", message: "unavailable" }, { status: 503, headers: { "Retry-After": "300" } })
    : Response.json(new URL(request.url).pathname.endsWith("/me") ? mockSession.user : mockSession)));
  const { api, queryClient, epoch } = createServices(fetcher, "https://app.test/api");
  const session = sessionQueryOptions(api);
  const me = { queryKey: ["me"], queryFn: async () => unwrap(await api.GET("/me")), staleTime: 0 };
  await queryClient.fetchQuery(session); await queryClient.fetchQuery(me);
  unavailable = true;
  await expect(queryClient.fetchQuery(session)).rejects.toBeInstanceOf(ApiError);
  await expect(queryClient.fetchQuery(me)).rejects.toBeInstanceOf(ApiError);
  expect(queryClient.getQueryData(session.queryKey)).toEqual(mockSession);
  expect(queryClient.getQueryData(me.queryKey)).toEqual(mockSession.user);
  expect(queryClient.getQueryState(session.queryKey)?.error).toMatchObject({ status: 503 });
  expect(epoch.current()).toBe(0);
  expect(fetcher).toHaveBeenCalledTimes(4);
  queryClient.clear();
});
