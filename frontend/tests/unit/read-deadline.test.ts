import { getEventListeners } from "node:events";

import { afterEach, describe, expect, it, vi } from "vitest";

import { createReadRetryFetch } from "@/lib/api/read-retry";

afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); });

function unavailable(message: string): Response {
  return Response.json({ message }, { status: 503, headers: { "Retry-After": "10", "X-Request-Id": message } });
}

describe("GET retry deadline", () => {
  it.each(["resolve", "reject"])("aborts a slow retry at thirty seconds and returns the last readable 503 (late %s)", async (settlement) => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const started = Date.now();
    const requests: Request[] = [];
    const last = unavailable("last unavailable");
    const fetcher = vi.fn((request: Request) => {
      requests.push(request);
      if (requests.length === 1) return Promise.resolve(unavailable("first unavailable"));
      if (requests.length === 2) return new Promise<Response>((resolve) => setTimeout(() => resolve(last), 8000));
      return new Promise<Response>((resolve, reject) => setTimeout(() => {
        if (settlement === "reject") reject(new TypeError("Late network failure"));
        else resolve(Response.json({ ok: true }));
      }, 12000));
    });
    let result: Response | undefined;
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    void promise.then((response) => { result = response; });

    await vi.advanceTimersByTimeAsync(29999);
    expect(result).toBeUndefined();
    expect(fetcher).toHaveBeenCalledTimes(3);
    await vi.advanceTimersByTimeAsync(1);

    expect(result?.status).toBe(503);
    expect(Date.now() - started).toBe(30000);
    expect(requests.at(-1)?.signal.aborted).toBe(true);
    expect(requests.at(1)?.signal.aborted).toBe(false);
    expect(result?.headers.get("X-Request-Id")).toBe("last unavailable");
    expect(await result?.json()).toEqual({ message: "last unavailable" });
    await vi.advanceTimersByTimeAsync(10000);
    expect(fetcher).toHaveBeenCalledTimes(3);
  });

  it("rejects caller cancellation during a noncooperative retry and clears its deadline", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const caller = new AbortController();
    const requests: Request[] = [];
    const fetcher = vi.fn((request: Request) => {
      requests.push(request);
      return requests.length === 1 ? Promise.resolve(unavailable("first")) : new Promise<Response>(() => {});
    });
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me", { signal: caller.signal }));
    const assertion = expect(promise).rejects.toMatchObject({ name: "AbortError" });
    await vi.advanceTimersByTimeAsync(10000);
    caller.abort();
    await assertion;
    expect(requests.at(-1)?.signal.aborted).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("prioritizes caller cancellation when it races the deadline", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const caller = new AbortController();
    const fetcher = vi.fn()
      .mockResolvedValueOnce(unavailable("first"))
      .mockImplementationOnce((request: Request) => {
        request.signal.addEventListener("abort", () => caller.abort(), { once: true });
        return new Promise<Response>(() => {});
      });
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me", { signal: caller.signal }));
    const assertion = expect(promise).rejects.toMatchObject({ name: "AbortError" });
    await vi.advanceTimersByTimeAsync(30000);
    await assertion;
    expect(fetcher).toHaveBeenCalledTimes(2);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("cleans up deadline timers and abort listeners after success", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const combine = AbortSignal.any.bind(AbortSignal);
    const signals: AbortSignal[] = [];
    vi.spyOn(AbortSignal, "any").mockImplementation((sources) => {
      const signal = combine(sources);
      signals.push(signal);
      return signal;
    });
    const requests: Request[] = [];
    const fetcher = vi.fn((request: Request) => {
      requests.push(request);
      return Promise.resolve(requests.length === 1 ? unavailable("first") : Response.json({ ok: true }));
    });
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    await vi.advanceTimersByTimeAsync(10000);
    expect((await promise).status).toBe(200);
    expect(vi.getTimerCount()).toBe(0);
    const budgetSignal = signals[0];
    if (!budgetSignal) throw new Error("Expected a combined deadline signal");
    expect(getEventListeners(budgetSignal, "abort")).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(30000);
    expect(requests.at(-1)?.signal.aborted).toBe(false);
  });

  it("still aborts a returned successful body when the caller cancels", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const caller = new AbortController();
    const requests: Request[] = [];
    const fetcher = vi.fn((request: Request) => {
      requests.push(request);
      return Promise.resolve(requests.length === 1 ? unavailable("first") : Response.json({ ok: true }));
    });
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me", { signal: caller.signal }));
    await vi.advanceTimersByTimeAsync(10000);
    await promise;
    caller.abort();
    expect(requests.at(-1)?.signal.aborted).toBe(true);
  });

  it("allows all three retries when Retry-After is zero", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const fetcher = vi.fn(() => Promise.resolve(new Response("unavailable", { status: 503, headers: { "Retry-After": "0" } })));
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    await vi.runAllTimersAsync();
    expect(await (await promise).text()).toBe("unavailable");
    expect(fetcher).toHaveBeenCalledTimes(4);
    expect(vi.getTimerCount()).toBe(0);
  });

  it.each([200, 503])("does not time out a slow initial %s response or start retries after its budget", async (status) => {
    vi.useFakeTimers();
    const fetcher = vi.fn(() => new Promise<Response>((resolve) => setTimeout(() => resolve(new Response("initial", { status })), 35000)));
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    await vi.advanceTimersByTimeAsync(35000);
    expect(await (await promise).text()).toBe("initial");
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("propagates a network failure before the deadline", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const failure = new TypeError("Network failed");
    const fetcher = vi.fn().mockResolvedValueOnce(unavailable("first")).mockRejectedValueOnce(failure);
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    const assertion = expect(promise).rejects.toBe(failure);
    await vi.advanceTimersByTimeAsync(10000);
    await assertion;
    expect(vi.getTimerCount()).toBe(0);
  });

  it("rejects an already cancelled caller without starting a request", async () => {
    const caller = new AbortController();
    caller.abort();
    const fetcher = vi.fn();
    await expect(createReadRetryFetch(fetcher)(new Request("https://app.test/api/me", { signal: caller.signal }))).rejects.toMatchObject({ name: "AbortError" });
    expect(fetcher).not.toHaveBeenCalled();
  });
});
