import { afterEach, expect, it, vi } from "vitest";

import { mockSession } from "../../fixtures/dto/session";
import { createCsrfFetch } from "@/lib/api/csrf-fetch";
import { queryKeys } from "@/lib/query/keys";
import { createServices } from "@/lib/services";

afterEach(() => vi.restoreAllMocks());

function deferredResponse() {
  let resolve: (response: Response) => void = () => undefined;
  const promise = new Promise<Response>((done) => { resolve = done; });
  return { promise, resolve };
}
const csrfInvalid = () => Response.json({ code: "csrf_invalid", message: "Refresh required" }, { status: 403 });

it("does not refresh or replay when csrf_invalid arrives after the request was cancelled", async () => {
  const first = deferredResponse();
  const caller = new AbortController();
  const fetcher = vi.fn().mockImplementationOnce(() => first.promise).mockResolvedValue(Response.json({ ok: true }));
  const refresh = vi.fn(() => Promise.resolve("new-csrf"));
  const request = new Request("https://app.test/api/auth/invitations/lookup", { method: "POST", body: JSON.stringify({ token: "A".repeat(43) }), signal: caller.signal });
  const result = createCsrfFetch({ baseFetch: fetcher, getCsrfToken: () => "initial-csrf", refreshCsrfToken: refresh })(request);
  const assertion = expect(result).rejects.toMatchObject({ name: "AbortError" });
  caller.abort(); first.resolve(csrfInvalid()); await assertion;
  expect(refresh).not.toHaveBeenCalled();
  expect(fetcher).toHaveBeenCalledTimes(1);
});

it("does not update global CSRF/session cache or replay after cancellation during refresh", async () => {
  const refreshResponse = deferredResponse();
  const caller = new AbortController();
  let posts = 0;
  const fetcher = vi.fn((request: Request) => {
    if (request.method === "GET") return refreshResponse.promise;
    posts += 1;
    return Promise.resolve(posts === 1 ? csrfInvalid() : Response.json({ accepted: true }));
  });
  const services = createServices(fetcher, "https://app.test/api");
  services.csrfTokenRef.current = "initial-csrf";
  const result = services.api.POST("/auth/invitations/lookup", { body: { token: "A".repeat(43) }, signal: caller.signal });
  const assertion = expect(result).rejects.toMatchObject({ name: "AbortError" });
  await vi.waitFor(() => expect(fetcher.mock.calls.some(([request]) => request.method === "GET")).toBe(true));
  caller.abort();
  refreshResponse.resolve(Response.json({ ...mockSession, csrf_token: "stale-generation-csrf" }));
  await assertion;
  expect(posts).toBe(1);
  expect(services.csrfTokenRef.current).toBe("initial-csrf");
  expect(services.queryClient.getQueryData(queryKeys.session())).toBeUndefined();
  services.queryClient.clear();
});

it.each([[401, "unauthorized"], [403, "not_member"]] as const)("preserves a received %s %s for global access-loss handling even after cancellation", async (status, code) => {
  const first = deferredResponse();
  const caller = new AbortController();
  const fetcher = vi.fn(() => first.promise);
  const refresh = vi.fn(() => Promise.resolve("new-csrf"));
  const result = createCsrfFetch({ baseFetch: fetcher, getCsrfToken: () => "initial-csrf", refreshCsrfToken: refresh })(new Request("https://app.test/api/me", { method: "PATCH", body: "{}", signal: caller.signal }));
  caller.abort(); first.resolve(Response.json({ code }, { status }));
  expect((await result).status).toBe(status);
  expect(refresh).not.toHaveBeenCalled();
});

it("still publishes a current session and retries with its refreshed CSRF token", async () => {
  const tokens: (string | null)[] = [];
  const session = { ...mockSession, csrf_token: "current-refreshed-csrf" };
  const fetcher = vi.fn((request: Request) => {
    if (request.method === "GET") return Promise.resolve(Response.json(session));
    tokens.push(request.headers.get("X-CSRF-Token"));
    return Promise.resolve(tokens.length === 1 ? csrfInvalid() : Response.json({ accepted: true }));
  });
  const services = createServices(fetcher, "https://app.test/api");
  services.csrfTokenRef.current = "initial-csrf";
  const result = await services.api.POST("/auth/invitations/lookup", { body: { token: "A".repeat(43) } });
  expect(result.response.status).toBe(200);
  expect(tokens).toEqual(["initial-csrf", "current-refreshed-csrf"]);
  expect(services.csrfTokenRef.current).toBe("current-refreshed-csrf");
  expect(services.queryClient.getQueryData(queryKeys.session())).toEqual(session);
  services.queryClient.clear();
});
