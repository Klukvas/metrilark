import { afterEach, describe, expect, it, vi } from "vitest";

import { createApiClient, unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { createReadRetryFetch } from "@/lib/api/read-retry";
import { retryAfterMs } from "@/lib/api/retry-after";

afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); });

describe("Retry-After", () => {
  it.each([[null, 1000], ["0", 0], ["1", 1000], ["10", 10000], ["11", 11000], ["300", 300000], ["1.5", 1000], ["invalid", 1000], ["-1", 1000], ["", 1000]] as const)("%s → %s ms", (header, expected) => {
    vi.useFakeTimers(); vi.setSystemTime(new Date("2026-11-14T12:00:00Z"));
    expect(retryAfterMs(header)).toBe(expected);
  });
  it("uses fake current time for HTTP dates and clamps past dates", () => {
    vi.useFakeTimers(); vi.setSystemTime(new Date("2026-11-14T12:00:00Z"));
    expect(retryAfterMs("Sat, 14 Nov 2026 12:00:10 GMT")).toBe(10000);
    expect(retryAfterMs("Sat, 14 Nov 2026 11:59:59 GMT")).toBe(0);
  });
});

function unavailable(seconds = "1") {
  return Response.json({ code: "temporarily_unavailable", message: "unavailable" }, { status: 503, headers: { "Retry-After": seconds } });
}

describe("bounded GET retries", () => {
  it("waits Retry-After plus jitter and returns the subsequent answer", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0.5);
    const fetcher = vi.fn().mockResolvedValueOnce(unavailable()).mockResolvedValueOnce(Response.json({ ok: true }));
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    await vi.advanceTimersByTimeAsync(1049); expect(fetcher).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1); expect((await promise).status).toBe(200); expect(fetcher).toHaveBeenCalledTimes(2);
  });
  it("never exceeds three retries or thirty seconds", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0.99);
    const started = Date.now();
    const fetcher = vi.fn(() => Promise.resolve(unavailable("10")));
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    await vi.runAllTimersAsync();
    expect((await promise).status).toBe(503); expect(fetcher).toHaveBeenCalledTimes(3);
    // A retry cannot start exactly at the deadline, even with an instant transport.
    expect(Date.now() - started).toBe(20000);
  });
  it("includes network time in the thirty second budget", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const fetcher = vi.fn(async () => { await new Promise((resolve) => setTimeout(resolve, 6000)); return unavailable("10"); });
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    await vi.runAllTimersAsync();
    expect((await promise).status).toBe(503); expect(fetcher).toHaveBeenCalledTimes(2);
  });
  it.each(["11", "300"])("does not retry Retry-After %s", async (seconds) => {
    const fetcher = vi.fn(() => Promise.resolve(unavailable(seconds)));
    expect((await createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"))).status).toBe(503);
    expect(fetcher).toHaveBeenCalledTimes(1);
  });
  it("never retries mutations or project-creation 429", async () => {
    const mutation = vi.fn(() => Promise.resolve(unavailable()));
    await createReadRetryFetch(mutation)(new Request("https://app.test/api/me", { method: "POST" }));
    expect(mutation).toHaveBeenCalledTimes(1);
    const rateLimited = vi.fn(() => Promise.resolve(new Response(null, { status: 429, headers: { "Retry-After": "86400" } })));
    await createReadRetryFetch(rateLimited)(new Request("https://app.test/api/projects"));
    expect(rateLimited).toHaveBeenCalledTimes(1);
  });
  it("cancels a pending wait when the query aborts", async () => {
    vi.useFakeTimers();
    const controller = new AbortController();
    const fetcher = vi.fn(() => Promise.resolve(unavailable()));
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me", { signal: controller.signal }));
    const assertion = expect(promise).rejects.toMatchObject({ name: "AbortError" });
    await vi.advanceTimersByTimeAsync(0); controller.abort(); await assertion;
    await vi.runAllTimersAsync(); expect(fetcher).toHaveBeenCalledTimes(1);
  });
  it("preserves retry headers and validation metadata through openapi-fetch", async () => {
    const api = createApiClient(() => Promise.resolve(unavailable("300")), "https://app.test/api");
    try { unwrap(await api.GET("/me")); throw new Error("Expected failure"); }
    catch (error) { expect(error).toBeInstanceOf(ApiError); expect((error as ApiError).retryAfterMs).toBe(300000); }
  });
});
