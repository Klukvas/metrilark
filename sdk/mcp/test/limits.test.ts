/** Cancellation and the total time of one tool call. */
import { setTimeout as delay } from "node:timers/promises";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { createClient } from "../src/api/client.js";
import { ORG, startMockApi, TOKEN, type MockApi } from "./mock-api.js";

let api: MockApi;
beforeEach(async () => {
  api = await startMockApi();
});
afterEach(async () => {
  await api.close();
});

const config = () => ({ apiOrigin: api.url, token: TOKEN, organizationId: ORG });
const get = (client: ReturnType<typeof createClient>, signal = new AbortController().signal) =>
  client.forCall(signal).get("/v1/orgs/{org_id}/projects");

describe("limits of a call", () => {
  it("aborts the request in flight when the client cancels", async () => {
    const client = createClient(config());
    const cancel = new AbortController();
    api.next.push({ delayMs: 5_000 });
    const pending = get(client, cancel.signal);
    await delay(30);
    cancel.abort();
    await expect(pending).rejects.toThrow("The request was cancelled.");
    // The queue is free again.
    await expect(get(client)).resolves.toBeDefined();
  });

  it("never sends a request cancelled while queued", async () => {
    const client = createClient(config());
    const cancel = new AbortController();
    api.next.push({ delayMs: 50 });
    const first = get(client);
    const second = get(client, cancel.signal);
    cancel.abort();
    await expect(second).rejects.toThrow("cancelled");
    await first;
    await delay(20);
    expect(api.seen).toHaveLength(1);
  });

  it("counts the time spent queued against the total", async () => {
    const slow = createClient(config(), { totalMs: 100 });
    api.next.push({ delayMs: 5_000 }, { delayMs: 5_000 });
    const results = await Promise.allSettled([get(slow), get(slow)]);
    expect(results.map((result) => result.status)).toEqual(["rejected", "rejected"]);
    expect(api.seen).toHaveLength(1);
  });

  it("does not wait for a Retry-After that outlasts the total", async () => {
    const waits: number[] = [];
    const client = createClient(config(), {
      totalMs: 10_000,
      sleep: (ms) => Promise.resolve(waits.push(ms)),
    });
    api.next.push({ status: 429, headers: { "retry-after": "20" } });
    await expect(get(client)).rejects.toThrow("Try again in 20 s.");
    expect(waits).toEqual([]);
  });
});
