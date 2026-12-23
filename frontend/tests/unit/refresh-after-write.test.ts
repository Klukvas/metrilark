import { QueryClient, QueryObserver, type QueryKey } from "@tanstack/react-query";
import { afterEach, describe, expect, it } from "vitest";

import { refreshAfterWrite } from "@/lib/query/refresh-after-write";

import { heldSource } from "./support/held-read";

/**
 * The read that settles after a write is one asked after it: a first read in
 * flight is restarted, not joined (TanStack joins a fetch of a query with no data).
 */

const clients: QueryClient[] = [];
afterEach(() => { clients.splice(0).forEach((client) => client.clear()); });

function newClient(): QueryClient {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 30_000 } } });
  clients.push(client);
  return client;
}

function watch(client: QueryClient, queryKey: QueryKey, queryFn: () => Promise<string>): () => void {
  return new QueryObserver(client, { queryKey, queryFn }).subscribe(() => undefined);
}

const settled = async (client: QueryClient, queryKey: QueryKey): Promise<void> => {
  await expect.poll(() => client.getQueryState(queryKey)?.fetchStatus).toBe("idle");
};

describe("refreshAfterWrite", () => {
  it("a first read held across the write is not stored: the read asked after the write is", async () => {
    const client = newClient();
    const source = heldSource("before");
    const stop = watch(client, ["list"], source.read);
    await expect.poll(() => source.reads).toBe(1);
    source.value = "after";
    await refreshAfterWrite(client, { queryKey: ["list"] });
    source.releaseFirst();
    await settled(client, ["list"]);
    expect(client.getQueryData(["list"])).toBe("after");
    expect(source.reads).toBe(2);
    stop();
  });

  it("a query with data is refetched as before", async () => {
    const client = newClient();
    const source = heldSource("before", { holdFirst: false });
    const stop = watch(client, ["list"], source.read);
    await expect.poll(() => client.getQueryData(["list"])).toBe("before");
    source.value = "after";
    await refreshAfterWrite(client, { queryKey: ["list"] });
    expect(client.getQueryData(["list"])).toBe("after");
    expect(source.reads).toBe(2);
    stop();
  });

  it("a query nobody watches is only marked stale", async () => {
    const client = newClient();
    client.setQueryData(["list"], "before");
    const source = heldSource("after", { holdFirst: false });
    client.getQueryCache().find({ queryKey: ["list"] })?.setOptions({ queryKey: ["list"], queryFn: source.read });
    await refreshAfterWrite(client, { queryKey: ["list"] });
    expect(client.getQueryState(["list"])?.isInvalidated).toBe(true);
    expect(client.getQueryData(["list"])).toBe("before");
    expect(source.reads).toBe(0);
  });

  it("a read outside the filter is left alone", async () => {
    const client = newClient();
    const other = heldSource("other");
    const stop = watch(client, ["other"], other.read);
    await expect.poll(() => other.reads).toBe(1);
    await refreshAfterWrite(client, { queryKey: ["list"] });
    other.releaseFirst();
    await settled(client, ["other"]);
    expect(client.getQueryData(["other"])).toBe("other");
    expect(other.reads).toBe(1);
    stop();
  });
});
