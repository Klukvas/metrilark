import { QueryClient } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ApiError } from "@/lib/api/errors";
import { StaleEpochError } from "@/lib/query/epoch";
import { NETWORK_RETRY_LIMIT, REPORT_QUEUE_RETRY_LIMIT, reportRetry, reportRetryDelay } from "@/lib/reports/retry-policy";

afterEach(() => { vi.useRealTimers(); });

const queue = (retryAfterMs = 5_000) => new ApiError(429, "rate_limited", "queue", { scope: "organization", retryAfterMs });

/** A report query with the policy, the way S5 wires it into `useReport`. */
function runQuery(queryFn: () => Promise<never>) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: reportRetry, retryDelay: reportRetryDelay } } });
  const settled = client.fetchQuery({ queryKey: ["report"], queryFn }).then(() => null, (error: unknown) => error);
  return settled;
}

describe("report queue 429 (scope organization)", () => {
  it("repeats no earlier than Retry-After, at most three times, then fails", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const queryFn = vi.fn(() => Promise.reject(queue()));
    const settled = runQuery(queryFn);
    await vi.advanceTimersByTimeAsync(0);
    expect(queryFn).toHaveBeenCalledTimes(1);
    for (let attempt = 2; attempt <= 1 + REPORT_QUEUE_RETRY_LIMIT; attempt += 1) {
      await vi.advanceTimersByTimeAsync(4_999);
      expect(queryFn).toHaveBeenCalledTimes(attempt - 1);
      await vi.advanceTimersByTimeAsync(1);
      expect(queryFn).toHaveBeenCalledTimes(attempt);
    }
    await vi.advanceTimersByTimeAsync(60_000);
    expect(queryFn).toHaveBeenCalledTimes(4);
    expect(await settled).toBeInstanceOf(ApiError);
  });

  it("adds 0–100 ms of jitter on top of Retry-After", () => {
    expect(reportRetryDelay(0, queue(5_000), () => 0)).toBe(5_000);
    expect(reportRetryDelay(0, queue(5_000), () => 0.999)).toBe(5_100);
  });

  it("returns the data once the queue lets it through", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0.5);
    const queryFn = vi.fn().mockRejectedValueOnce(queue(4_000)).mockResolvedValueOnce({ ok: true });
    const client = new QueryClient({ defaultOptions: { queries: { retry: reportRetry, retryDelay: reportRetryDelay } } });
    const pending = client.fetchQuery({ queryKey: ["report"], queryFn });
    await vi.advanceTimersByTimeAsync(4_049);
    expect(queryFn).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(await pending).toEqual({ ok: true });
  });

  it("leaves a wait above the cap to the user instead of a hidden pending query", () => {
    expect(reportRetry(0, queue(300_000))).toBe(false);
  });
});

describe("report cap 429 (scope user)", () => {
  const own = (retryAfterMs = 5_000) => new ApiError(429, "rate_limited", "own", { scope: "user", retryAfterMs });

  it("repeats like the organization queue, at most three times", () => {
    expect(reportRetry(0, own())).toBe(true);
    expect(reportRetry(REPORT_QUEUE_RETRY_LIMIT - 1, own())).toBe(true);
    expect(reportRetry(REPORT_QUEUE_RETRY_LIMIT, own())).toBe(false);
    expect(reportRetryDelay(0, own(5_000), () => 0)).toBe(5_000);
  });

  it("does not repeat another scope", () => {
    const other = new ApiError(429, "rate_limited", "x", { scope: "ip_prefix", retryAfterMs: 1_000 });
    expect(reportRetry(0, other)).toBe(false);
  });
});

describe("no repeat at the query level", () => {
  it.each([
    ["429 without scope", new ApiError(429, "rate_limited", "x", { retryAfterMs: 1_000 })],
    ["429 scope project", new ApiError(429, "rate_limited", "x", { scope: "project", retryAfterMs: 1_000 })],
    ["503 (the transport already repeated it)", new ApiError(503, "temporarily_unavailable", "x", { retryAfterMs: 1_000 })],
    ["422", new ApiError(422, "raw_not_retained", "x")],
    ["500", new ApiError(500, "internal_error", "x")],
  ])("%s fails after one call", async (_name, error) => {
    vi.useFakeTimers();
    const queryFn = vi.fn(() => Promise.reject(error));
    const settled = runQuery(queryFn);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(queryFn).toHaveBeenCalledTimes(1);
    expect(await settled).toBe(error);
  });

  it("never repeats a stale epoch", () => {
    expect(reportRetry(0, new StaleEpochError())).toBe(false);
  });
});

describe("network failures", () => {
  it("keep the app default: two repeats with react-query's backoff", async () => {
    vi.useFakeTimers();
    const queryFn = vi.fn(() => Promise.reject(new TypeError("Failed to fetch")));
    const settled = runQuery(queryFn);
    await vi.advanceTimersByTimeAsync(999);
    expect(queryFn).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(queryFn).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(queryFn).toHaveBeenCalledTimes(1 + NETWORK_RETRY_LIMIT);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(queryFn).toHaveBeenCalledTimes(1 + NETWORK_RETRY_LIMIT);
    expect(await settled).toBeInstanceOf(TypeError);
  });
});
