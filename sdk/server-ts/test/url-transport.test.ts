import { describe, expect, it } from "vitest";
import { Metrilark } from "../src/client.js";
import { cleanForWire, cleanUrl, transportUrl } from "../src/privacy.js";
import type { CleanUrl } from "../src/privacy.js";
import type { EventInput, Notice, WireRequest } from "../src/types.js";
import { prepareEvent } from "../src/validation.js";
import { KEY, accepted, fixture, response } from "./helpers.js";

const keys = [
  "utm_source",
  "utm_medium",
  "utm_campaign",
  "utm_term",
  "utm_content",
  "ref",
] as const;
type TransportVector = {
  id: string;
  input: { sdk_url?: string; prepared_url?: CleanUrl };
  expected: {
    transport: string | null;
    prepared: CleanUrl;
    input_bytes: number | null;
    canonical_bytes: number;
    transport_bytes: number | null;
  };
};
const vectors = fixture<{ cases: TransportVector[] }>("privacy/url_transport.json").cases;
function canonical(url: CleanUrl): string {
  const query = new URLSearchParams(
    keys.flatMap((key) => (url[key] === null ? [] : [[key, url[key]]])),
  ).toString();
  return `${url.host === null ? "" : `https://${url.host}`}${url.path}${query ? `?${query}` : ""}`;
}
function structure(host: string): CleanUrl {
  return {
    host,
    path: "/",
    utm_source: "%".repeat(128),
    utm_medium: "%".repeat(128),
    utm_campaign: "%".repeat(128),
    utm_term: "%".repeat(128),
    utm_content: "%".repeat(128),
    ref: "%".repeat(128),
  };
}

describe("all immutable privacy/url_transport fixtures", () => {
  for (const vector of vectors)
    it(vector.id, () => {
      const raw = vector.input.sdk_url;
      const original = raw === undefined ? vector.input.prepared_url : cleanUrl(raw);
      if (!original) throw new Error("Missing fixture structure");
      const before = structuredClone(original);
      const result = transportUrl(original);
      expect(original).toEqual(before);
      expect(result.url).toBe(vector.expected.transport);
      expect(result.prepared).toEqual(vector.expected.prepared);
      expect(result.droppedParameters).toBe(
        keys.filter((key) => original[key] !== null && result.prepared[key] === null).length,
      );
      expect(raw === undefined ? null : Buffer.byteLength(raw)).toBe(vector.expected.input_bytes);
      expect(Buffer.byteLength(canonical(original))).toBe(vector.expected.canonical_bytes);
      expect(result.url === null ? null : Buffer.byteLength(result.url)).toBe(
        vector.expected.transport_bytes,
      );
      if (raw !== undefined) {
        expect(cleanUrl(canonical(original))).toEqual(original);
        const event = cleanForWire({ name: "pageview", url: raw });
        expect(event.url ?? null).toBe(result.url);
        if (Buffer.byteLength(raw) > 2048)
          expect(() => prepareEvent({ name: "pageview", url: raw }, Date.now())).toThrow();
      }
      if (result.url !== null) {
        expect(Buffer.byteLength(result.url)).toBeLessThanOrEqual(2048);
        expect(cleanUrl(result.url)).toEqual(result.prepared);
        expect(cleanUrl(canonical(cleanUrl(result.url)))).toEqual(result.prepared);
      }
    });
});

it.each([1, 2, 3, 4, 5, 6])(
  "drops exactly the last %s present parameters in privacy priority",
  (dropped) => {
    const querySize =
      keys.slice(0, 6 - dropped).reduce((size, key) => size + key.length + 1 + 384, 0) +
      Math.max(0, 6 - dropped - 1);
    const baseSize = 2048 - (querySize ? querySize + 1 : 0);
    const original = structure("a".repeat(baseSize - 9));
    const result = transportUrl(original);
    expect(result.url).not.toBeNull();
    expect(Buffer.byteLength(result.url ?? "")).toBe(2048);
    expect(result.droppedParameters).toBe(dropped);
    for (const [index, key] of keys.entries())
      expect(result.prepared[key]).toBe(index < 6 - dropped ? "%".repeat(128) : null);
  },
);

it.each([2048, 2049])("enforces output boundary %s independently of input validation", (bytes) => {
  const original = {
    ...structure("a".repeat(bytes - 9)),
    ...Object.fromEntries(keys.map((key) => [key, null])),
  } as CleanUrl;
  const result = transportUrl(original);
  if (bytes === 2048) expect(Buffer.byteLength(result.url ?? "")).toBe(2048);
  else expect(result.url).toBeNull();
});

it("keeps the 2048/2049-byte limit for the wire event", () => {
  const raw = `/${"é".repeat(1023)}a`;
  expect(Buffer.byteLength(raw)).toBe(2048);
  expect(() => prepareEvent({ name: "pageview", url: raw }, Date.now())).not.toThrow();
  expect(() => prepareEvent({ name: "pageview", url: `${raw}a` }, Date.now())).toThrow();
});

describe("raw url and referrer longer than 2048 bytes are cleaned, not refused", () => {
  function capture() {
    const requests: WireRequest[] = [];
    const notices: Notice[] = [];
    const client = new Metrilark({
      backendKey: KEY,
      endpoint: "https://ingest.example/v1/events",
      onNotice: (notice) => notices.push(notice),
      transport: async (request) => {
        requests.push(request);
        return accepted(request);
      },
    });
    const sent = () => JSON.parse(requests[0]?.body ?? "").events[0] as Record<string, unknown>;
    return { client, notices, sent };
  }

  it("a long path is cut by stage one to the 512-byte path limit", async () => {
    const { client, sent } = capture();
    const url = `https://shop.example/${"catalog/".repeat(400)}item`;
    expect(Buffer.byteLength(url)).toBeGreaterThan(2048);
    await client.send({ name: "pageview", url });
    const wire = sent().url as string;
    expect(Buffer.byteLength(wire)).toBeLessThanOrEqual(2048);
    expect(wire.endsWith("/:truncated")).toBe(true);
  });

  it("a long query loses only its oversized values and the event goes out", async () => {
    const { client, sent } = capture();
    const url = `https://shop.example/a?utm_source=${"x".repeat(3000)}&utm_medium=mail`;
    await client.send({ name: "pageview", url });
    expect(sent().url).toBe("https://shop.example/a?utm_medium=mail");
  });

  it("a long referrer keeps only its host", async () => {
    const { client, sent } = capture();
    await client.send({
      name: "pageview",
      referrer: `https://www.search.example/q?${"q=x&".repeat(1000)}`,
    });
    expect(sent().referrer).toBe("https://www.search.example/");
  });
});

it("an invalid event in an array leaves the queue and the network untouched", async () => {
  const requests: WireRequest[] = [];
  const notices: Notice[] = [];
  const client = new Metrilark({
    backendKey: KEY,
    endpoint: "https://ingest.example/v1/events",
    onNotice: (notice) => notices.push(notice),
    transport: async (request) => {
      requests.push(request);
      return accepted(request);
    },
  });
  client.track({ name: "existing" });
  await expect(
    client.send([
      { name: "pageview", url: "/a" },
      { name: "pageview", business_key: "has space" },
    ]),
  ).rejects.toThrow();
  expect(client.pending).toBe(1);
  expect(requests).toEqual([]);
  expect(notices).toEqual([]);
});

it("retains events when IDNA growth omits URL and counts preparation only once across retries", async () => {
  const raw = vectors.find((vector) => vector.id === "long-idn")?.input.sdk_url;
  if (raw === undefined) throw new Error("Missing long-idn fixture");
  const requests: WireRequest[] = [];
  const notices: Notice[] = [];
  const client = new Metrilark({
    backendKey: KEY,
    endpoint: "https://ingest.example/v1/events",
    random: () => 0,
    onNotice: (notice) => notices.push(notice),
    clock: { wall: () => Date.now(), monotonic: () => 0, sleep: async () => {} },
    transport: async (request) => {
      requests.push(request);
      return requests.length === 1 ? response(503) : accepted(request);
    },
  });
  await expect(
    client.send([{ name: "purchase", url: raw }, { name: "invalid name" }]),
  ).rejects.toThrow();
  expect(notices).toEqual([]);
  expect(client.pending).toBe(0);
  const report = await client.send({
    name: "purchase",
    url: raw,
    properties: { plan: "pro" },
    business_key: "order-1",
  });
  expect(report.batches[0]?.discarded).toBe(0);
  expect(requests).toHaveLength(2);
  expect(requests[0]?.body).toBe(requests[1]?.body);
  const event = JSON.parse(requests[0]?.body ?? "").events[0] as EventInput;
  expect(event).not.toHaveProperty("url");
  expect(event).toMatchObject({
    name: "purchase",
    properties: { plan: "pro" },
    business_key: "order-1",
  });
  expect(notices).toEqual([{ type: "url_truncation", count: 1, reason: "url" }]);
});

it("counts dropped parameters atomically once and retries the same prepared payload", async () => {
  // IDNA expansion moves this valid raw URL over the transport boundary.
  const raw = `https://${"例.".repeat(180)}example/a?${keys.map((key) => `${key}=${"%".repeat(128)}`).join("&")}`;
  expect(Buffer.byteLength(raw)).toBeLessThanOrEqual(2048);
  const cleaned = transportUrl(cleanUrl(raw));
  expect(cleaned.droppedParameters).toBeGreaterThan(0);
  const notices: Notice[] = [];
  const requests: WireRequest[] = [];
  const client = new Metrilark({
    backendKey: KEY,
    endpoint: "https://ingest.example/v1/events",
    random: () => 0,
    onNotice: (notice) => notices.push(notice),
    clock: { wall: () => Date.now(), monotonic: () => 0, sleep: async () => {} },
    transport: async (request) => {
      requests.push(request);
      return requests.length === 1 ? response(503) : accepted(request);
    },
  });
  await expect(
    client.send([{ name: "pageview", url: raw }, { name: "invalid name" }]),
  ).rejects.toThrow();
  expect(notices).toEqual([]);
  expect(requests).toEqual([]);
  expect(client.pending).toBe(0);
  await client.send({ name: "pageview", url: raw });
  expect(JSON.parse(requests[0]?.body ?? "").events[0].url).toBe(cleaned.url);
  expect(requests).toHaveLength(2);
  expect(requests[0]?.body).toBe(requests[1]?.body);
  expect(notices).toEqual([
    { type: "url_truncation", count: cleaned.droppedParameters, reason: "query_parameter" },
  ]);
});

it.each([
  "custom:/a\\b%",
  "/prices/%GG/%2Bplus%",
  "https://Example.com.../a?utm_source=я+мир&utm_medium=%2B%26%23%25%5C",
  "/каталог?utm_source=中文&utm_medium=%2B%26%23",
  "https://0x7f.1../a?utm_source=one+two&utm_content=x%26y%23z%2B",
])("preserves computed canonical and wire structures for own edge case %s", (raw) => {
  const actual = cleanUrl(raw);
  expect(cleanUrl(canonical(actual))).toEqual(actual);
  const event = cleanForWire({ name: "pageview", url: raw });
  expect(event.url).toBeDefined();
  expect(cleanUrl(event.url ?? "")).toEqual(actual);
  expect(cleanForWire(event)).toEqual(event);
});
