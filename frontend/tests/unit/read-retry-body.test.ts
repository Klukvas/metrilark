import { getEventListeners } from "node:events";

import { afterEach, describe, expect, it, vi } from "vitest";

import { createApiClient } from "@/lib/api/client";
import { createReadRetryFetch } from "@/lib/api/read-retry";

afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); });

function unavailable(message: string): Response {
  return Response.json({ message }, { status: 503, headers: { "Retry-After": "1", "X-Request-Id": message } });
}

function pendingBody(status = 200) {
  const cancel = vi.fn();
  const response = new Response(new ReadableStream<Uint8Array>({
    start(controller) { controller.enqueue(new TextEncoder().encode('{"message":"partial')); },
    cancel,
  }), { status, headers: { "Content-Type": "application/json", "Retry-After": "1", "X-Request-Id": "incomplete" } });
  return { response, cancel };
}

describe("GET retry response bodies", () => {
  it.each([200, 503])("bounds a hanging retry %s body and returns the last complete 503", async (status) => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const hanging = pendingBody(status);
    const requests: Request[] = [];
    const fetcher = vi.fn((request: Request) => {
      requests.push(request);
      return Promise.resolve(requests.length === 1 ? unavailable("first") : requests.length === 2 ? unavailable("last complete") : hanging.response);
    });
    let result: Response | undefined;
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    void promise.then((response) => { result = response; });

    await vi.advanceTimersByTimeAsync(29999);
    expect(result).toBeUndefined();
    expect(fetcher).toHaveBeenCalledTimes(3);
    await vi.advanceTimersByTimeAsync(1);

    expect(result?.status).toBe(503);
    expect(result?.headers.get("X-Request-Id")).toBe("last complete");
    expect(await result?.json()).toEqual({ message: "last complete" });
    expect(requests.at(-1)?.signal.aborted).toBe(true);
    expect(hanging.cancel).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("rejects caller cancellation while reading a retry body and releases its reader", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const caller = new AbortController();
    const hanging = pendingBody();
    const requests: Request[] = [];
    const fetcher = vi.fn((request: Request) => {
      requests.push(request);
      return Promise.resolve(requests.length === 1 ? unavailable("first") : hanging.response);
    });
    const request = new Request("https://app.test/api/me", { signal: caller.signal });
    const promise = createReadRetryFetch(fetcher)(request);
    const assertion = expect(promise).rejects.toMatchObject({ name: "AbortError" });
    await vi.advanceTimersByTimeAsync(1000);
    caller.abort();
    await assertion;

    expect(hanging.cancel).toHaveBeenCalledTimes(1);
    expect(hanging.response.body?.locked).toBe(false);
    expect(requests.at(-1)?.signal.aborted).toBe(true);
    expect(getEventListeners(request.signal, "abort")).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("counts the ordinary initial response body in the retry budget", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        setTimeout(() => { controller.enqueue(new TextEncoder().encode('{"message":"initial"}')); controller.close(); }, 35000);
      },
    });
    const fetcher = vi.fn(() => Promise.resolve(new Response(body, { status: 503, headers: { "Retry-After": "1" } })));
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    await vi.advanceTimersByTimeAsync(30000);
    expect(fetcher).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(5000);
    expect(await (await promise).json()).toEqual({ message: "initial" });
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("cancels a hanging initial 503 body when the caller aborts", async () => {
    vi.useFakeTimers();
    const caller = new AbortController();
    const hanging = pendingBody(503);
    const fetcher = vi.fn(() => Promise.resolve(hanging.response));
    const request = new Request("https://app.test/api/me", { signal: caller.signal });
    const promise = createReadRetryFetch(fetcher)(request);
    const assertion = expect(promise).rejects.toMatchObject({ name: "AbortError" });
    await vi.advanceTimersByTimeAsync(35000);
    expect(fetcher).toHaveBeenCalledTimes(1);
    caller.abort();
    await assertion;
    expect(hanging.cancel).toHaveBeenCalledTimes(1);
    expect(hanging.response.body?.locked).toBe(false);
    expect(getEventListeners(request.signal, "abort")).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("keeps time spent reading the initial body when bounding a subsequent body", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const initial = new Response(new ReadableStream<Uint8Array>({
      start(controller) {
        setTimeout(() => { controller.enqueue(new TextEncoder().encode('{"message":"initial"}')); controller.close(); }, 20000);
      },
    }), { status: 503, headers: { "Retry-After": "1" } });
    const hanging = pendingBody();
    const fetcher = vi.fn().mockResolvedValueOnce(initial).mockResolvedValueOnce(hanging.response);
    let result: Response | undefined;
    const promise = createReadRetryFetch(fetcher)(new Request("https://app.test/api/me"));
    void promise.then((response) => { result = response; });
    await vi.advanceTimersByTimeAsync(29999);
    expect(result).toBeUndefined();
    await vi.advanceTimersByTimeAsync(1);
    expect(result?.status).toBe(503);
    expect(await result?.json()).toEqual({ message: "initial" });
    expect(fetcher).toHaveBeenCalledTimes(2);
    expect(hanging.cancel).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("fully buffers successful retry bodies and preserves the HTTP response metadata", async () => {
    vi.useFakeTimers(); vi.spyOn(Math, "random").mockReturnValue(0);
    const success = new Response(new ReadableStream<Uint8Array>({
      start(controller) {
        setTimeout(() => { controller.enqueue(new TextEncoder().encode('{"id":"user"}')); controller.close(); }, 2000);
      },
    }), { status: 201, statusText: "Created", headers: { "Content-Type": "application/json", "X-Request-Id": "success" } });
    Object.defineProperties(success, { url: { value: "https://app.test/api/me" }, redirected: { value: true }, type: { value: "basic" } });
    const fetcher = vi.fn().mockResolvedValueOnce(unavailable("first")).mockResolvedValueOnce(success);
    const client = createApiClient(createReadRetryFetch(fetcher), "https://app.test/api");
    let complete = false;
    const promise = client.GET("/me");
    void promise.then(() => { complete = true; });
    await vi.advanceTimersByTimeAsync(1999);
    expect(complete).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    const result = await promise;
    expect(result.data).toEqual({ id: "user" });
    expect(result.response.status).toBe(201);
    expect(result.response.statusText).toBe("Created");
    expect(result.response.headers.get("X-Request-Id")).toBe("success");
    expect(result.response.url).toBe(success.url);
    expect(result.response.redirected).toBe(true);
    expect(result.response.type).toBe("basic");
    expect(vi.getTimerCount()).toBe(0);
  });
});
